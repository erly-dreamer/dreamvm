//! The reservation and publication epoch protocol, including the `Inbox` side.

use super::*;

#[cfg(test)]
std::thread_local! {
    pub(super) static DEFERRED_SCAN_STEPS: Cell<usize> = const { Cell::new(0) };
}

/// Allocation-complete replacement of one deferred-message placeholder.
///
/// The retained publication reservation freezes the exact inbox structure
/// while the destination heap builds one bounded slice. Yielding drops this
/// token without changing the queue. Completion consumes it after the built
/// message tuple has been projected into private scheduler scratch.
#[doc(hidden)]
#[must_use = "a deferred-message reservation must publish or cancel"]
pub struct DeferredMessagePublicationReservation {
    reservation: InboxPublicationReservation,
    final_state: InboxPublicationSnapshot,
    index: usize,
    id: u64,
    message_count: usize,
    priority: bool,
    data_mode: InboxMessageDataMode,
    queued_on_heap_fragment_words: Option<u32>,
    priority_marker_scan: Option<InboxPriorityMessageMarkerScan>,
}

/// The original selected receive participating in one monitor-flush terminal.
/// Mailbox-await keeps its independent cursor semantics; fiber receive resets
/// the bytecode cursors through its existing terminal.
pub(crate) enum DeferredMonitorReceive {
    Fiber(ResidentReceiveCandidate),
    MailboxAwait(ResidentMailboxAwaitCandidate),
}

impl DeferredMonitorReceive {
    fn ordinary_index(
        &self,
        inbox: &Inbox,
    ) -> Result<Option<usize>, ResidentReceiveCandidateRejection> {
        let (lane, index) = match self {
            Self::Fiber(candidate) => {
                inbox.validate_resident_receive_candidate(candidate)?;
                (candidate.lane, candidate.index)
            }
            Self::MailboxAwait(candidate) => {
                inbox.validate_resident_mailbox_await_candidate(candidate)?;
                (candidate.lane, candidate.index)
            }
        };
        Ok(matches!(lane, ResidentReceiveLane::Ordinary).then_some(index))
    }

    fn commit(self, inbox: &mut Inbox) -> ResidentInboxMsgToken {
        match self {
            Self::Fiber(candidate) => inbox.commit_resident_receive_candidate(candidate),
            Self::MailboxAwait(candidate) => {
                inbox.commit_resident_mailbox_await_candidate(candidate)
            }
        }
    }
}

#[cfg(test)]
std::thread_local! {
    static REFUSE_DEFERRED_MONITOR_FLUSH_MATCH: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) fn refuse_deferred_monitor_flush_match_for_test(ordinal: usize) {
    assert!(ordinal != 0);
    REFUSE_DEFERRED_MONITOR_FLUSH_MATCH.with(|selected| selected.set(Some(ordinal)));
}

/// Exact original deferred slots reserved for one monitor flush.
/// The receipt contains no message roots or source owners.
pub(crate) struct PreparedDeferredMonitorFlush {
    reservation: InboxPublicationReservation,
    snapshot: InboxPublicationSnapshot,
    indices: Vec<usize>,
    receive: Option<DeferredMonitorReceive>,
}

impl PreparedDeferredMonitorFlush {
    pub(crate) fn len(&self) -> usize {
        self.indices.len()
    }
}

/// Short publication receipt for an owned arrival deferred at its original slot.
pub(crate) struct DeferredArrivalPublication {
    reservation: InboxPublicationReservation,
    final_state: InboxPublicationSnapshot,
    marker: Box<Signal>,
    priority: bool,
    data_mode: InboxMessageDataMode,
}

/// Allocation-complete conversion of one selected signal-fold placeholder.
#[doc(hidden)]
#[must_use = "a signal-fold reservation must publish or cancel"]
pub struct ResidentSignalFoldPublicationReservation {
    reservation: InboxPublicationReservation,
    final_state: InboxPublicationSnapshot,
    pub(super) index: usize,
    generation: core::num::NonZeroU64,
    monitor_down: Option<ResidentMonitorDownMessageBox>,
    priority: bool,
    source_signal_epoch: Option<core::num::NonZeroU64>,
    data_mode: InboxMessageDataMode,
    priority_marker_scan: Option<InboxPriorityMessageMarkerScan>,
    root_count: usize,
}

impl ResidentSignalFoldPublicationReservation {
    /// Retain the original arrival epoch when this signal folds into a lane
    /// whose publication order is reserved later than the signal was accepted.
    pub(crate) fn set_source_signal_epoch(&mut self, epoch: Option<core::num::NonZeroU64>) {
        assert!(self.source_signal_epoch.is_none());
        self.source_signal_epoch = epoch;
    }

    /// Exact identity of the message reserved by this signal conversion.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        SelectedInboxMessageBookmark {
            priority: self.priority,
            epoch: self.reservation.epoch,
        }
    }

    /// Add a checked candidate-term reference to the prepublication marker
    /// scan. Nonpriority publications have no marker scan.
    #[doc(hidden)]
    pub fn observe_priority_marker_reference(&mut self, reference: [u32; 3]) {
        if let Some(scan) = &mut self.priority_marker_scan {
            scan.observe_internal_reference(reference);
        }
    }

    /// Whether this reservation publishes into the priority queue.
    #[doc(hidden)]
    pub const fn is_priority(&self) -> bool {
        self.priority
    }
}

impl DeferredMessagePublicationReservation {
    /// Add a checked candidate-term reference to the prepublication marker
    /// scan. Nonpriority publications have no marker scan.
    #[doc(hidden)]
    pub fn observe_priority_marker_reference(&mut self, reference: [u32; 3]) {
        if let Some(scan) = &mut self.priority_marker_scan {
            scan.observe_internal_reference(reference);
        }
    }

    /// Whether the original deferred source occupies the priority lane.
    #[doc(hidden)]
    pub const fn is_priority(&self) -> bool {
        self.priority
    }
}

/// Precommit rejection of an exact resident inbox publication credit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentInboxPublicationCreditRejection {
    /// The candidate was prepared by a different inbox.
    ForeignInbox,
    /// The candidate no longer owns the inbox's active reservation epoch.
    StaleEpoch,
    /// Queue structure changed after the candidate reserved its exact shape.
    StructureChanged,
}

#[derive(Debug)]
pub(super) struct InboxPublicationBrand {
    pub(super) issued_epoch: AtomicU64,
    pub(super) active_epoch: AtomicU64,
}

#[derive(Debug)]
pub(super) struct InboxPublicationIdentity {
    pub(super) brand: Arc<InboxPublicationBrand>,
}

impl InboxPublicationIdentity {
    pub(super) fn new() -> Self {
        Self {
            brand: Arc::new(InboxPublicationBrand {
                issued_epoch: AtomicU64::new(0),
                active_epoch: AtomicU64::new(0),
            }),
        }
    }

    pub(super) fn reserve(
        &self,
    ) -> Result<InboxPublicationReservation, ResidentInboxPublicationReservationRejection> {
        if self.brand.active_epoch.load(Ordering::Acquire) != 0 {
            return Err(ResidentInboxPublicationReservationRejection::Busy);
        }
        let epoch = self
            .issue_epoch()
            .ok_or(ResidentInboxPublicationReservationRejection::EpochExhausted)?;
        if self
            .brand
            .active_epoch
            .compare_exchange(0, epoch.get(), Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Err(ResidentInboxPublicationReservationRejection::Busy);
        }
        Ok(InboxPublicationReservation {
            brand: Arc::clone(&self.brand),
            epoch,
            rollback: None,
            cancel_on_drop: true,
        })
    }

    pub(super) fn issue_epoch(&self) -> Option<NonZeroU64> {
        let prior = self
            .brand
            .issued_epoch
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(1)
            })
            .ok()?;
        NonZeroU64::new(prior.checked_add(1)?)
    }
}

/// The inbox cursors and counters before or after one admitted publication.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct InboxPublicationSnapshot {
    pub(super) entries_len: usize,
    entries_capacity: usize,
    pub(super) priority_messages_len: usize,
    priority_messages_capacity: usize,
    pub(super) save_ptr: usize,
    pub(super) priority_save_ptr: usize,
    pub(super) receive_private_end: usize,
    pub(super) priority_receive_private_end: usize,
    pub(super) receive_inner_end: usize,
    pub(super) priority_receive_inner_end: usize,
    pub(super) message_counts: u64,
    pub(super) deferred_message_count: usize,
    pub(super) signal_count: usize,
    pub(super) signal_floor: usize,
    pub(super) removals: u64,
}

impl InboxPublicationSnapshot {
    pub(super) fn after_message(
        self,
        priority: bool,
        message_counts: u64,
    ) -> Option<InboxPublicationSnapshot> {
        Some(InboxPublicationSnapshot {
            entries_len: if priority {
                self.entries_len
            } else {
                self.entries_len.checked_add(1)?
            },
            entries_capacity: self.entries_capacity,
            priority_messages_len: if priority {
                self.priority_messages_len.checked_add(1)?
            } else {
                self.priority_messages_len
            },
            priority_messages_capacity: self.priority_messages_capacity,
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            receive_private_end: self.receive_private_end,
            priority_receive_private_end: self.priority_receive_private_end,
            receive_inner_end: self.receive_inner_end,
            priority_receive_inner_end: self.priority_receive_inner_end,
            message_counts,
            deferred_message_count: self.deferred_message_count,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }

    fn after_signal(self, signal_count: usize) -> Option<InboxPublicationSnapshot> {
        Some(InboxPublicationSnapshot {
            entries_len: self.entries_len.checked_add(1)?,
            entries_capacity: self.entries_capacity,
            priority_messages_len: self.priority_messages_len,
            priority_messages_capacity: self.priority_messages_capacity,
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            receive_private_end: self.receive_private_end,
            priority_receive_private_end: self.priority_receive_private_end,
            receive_inner_end: self.receive_inner_end,
            priority_receive_inner_end: self.priority_receive_inner_end,
            message_counts: self.message_counts,
            deferred_message_count: self.deferred_message_count,
            signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub(super) struct InboxPublicationRollback {
    snapshot: InboxPublicationSnapshot,
}

#[derive(Debug)]
pub(super) struct InboxPublicationReservation {
    pub(super) brand: Arc<InboxPublicationBrand>,
    pub(super) epoch: NonZeroU64,
    pub(super) rollback: Option<InboxPublicationRollback>,
    pub(super) cancel_on_drop: bool,
}

impl InboxPublicationReservation {
    pub(super) fn seal(mut self, snapshot: InboxPublicationSnapshot) -> Self {
        self.rollback = Some(InboxPublicationRollback { snapshot });
        self
    }

    fn validate(
        &self,
        inbox: &Inbox,
        final_state: InboxPublicationSnapshot,
        expected_final_state: Option<InboxPublicationSnapshot>,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        if !Arc::ptr_eq(&self.brand, &inbox.publication_identity.brand) {
            return Err(ResidentInboxPublicationCreditRejection::ForeignInbox);
        }
        if self.brand.active_epoch.load(Ordering::Acquire) != self.epoch.get() {
            return Err(ResidentInboxPublicationCreditRejection::StaleEpoch);
        }
        let Some(rollback) = self.rollback else {
            return Err(ResidentInboxPublicationCreditRejection::StructureChanged);
        };
        if rollback.snapshot != inbox.publication_snapshot()
            || expected_final_state != Some(final_state)
        {
            return Err(ResidentInboxPublicationCreditRejection::StructureChanged);
        }
        Ok(())
    }

    pub(super) fn arm_postcommit(&mut self) {
        self.cancel_on_drop = false;
    }

    fn finish(self) {
        self.brand.active_epoch.store(0, Ordering::Release);
    }
}

impl Drop for InboxPublicationReservation {
    fn drop(&mut self) {
        if self.cancel_on_drop {
            let _ = self.brand.active_epoch.compare_exchange(
                self.epoch.get(),
                0,
                Ordering::AcqRel,
                Ordering::Acquire,
            );
        }
    }
}

/// Allocation-complete resident signal awaiting the scheduler-owned heap
/// install transaction.
///
/// Its inert slots and recipe remain private. The future upper terminal must
/// prepare the existing owned-term cohort installer under the complete
/// RootInventory, fill every slot, convert the typed recipe, and only then
/// return a publishable signal. This process-only cut intentionally exposes no
/// raw slot or panic fallback.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident signal must install or retire"]
pub struct PreparedResidentSignalPublication {
    pub(super) credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prevalidated resident signal must install in its exact scheduler terminal"]
pub struct PrevalidatedResidentSignalPublication {
    pub(super) credit: ResidentSignalPublicationCredit,
    pub(super) roots: Option<ResidentSignalOwnedRoots>,
    pub(super) target: PreparedSignalTarget,
    pub(super) _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// A credit-validated identity publication with no process-word roles.
/// The existing final Signal allocation stays beside its original credit;
/// rollback still restores the exact guarded source.
pub(super) struct PrevalidatedRootlessSignalPublication {
    credit: ResidentSignalPublicationCredit,
    signal: Box<Signal>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PrevalidatedRootlessSignalPublication {
    fn new(
        credit: ResidentSignalPublicationCredit,
        mut storage: Box<Signal>,
        signal: Signal,
    ) -> Self {
        *storage = signal;
        Self {
            credit,
            signal: storage,
            _thread_bound: std::marker::PhantomData,
        }
    }

    pub(super) fn into_identity_staged_entry(self) -> StagedEntry {
        let Self {
            credit,
            signal,
            _thread_bound: _,
        } = self;
        drop(credit);
        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(*signal)))
    }

    pub(super) fn publish_into(mut self, inbox: &mut Inbox) -> (bool, u64) {
        self.credit.reservation.arm_postcommit();
        let (retired, units, admissions) =
            inbox.publish_scheduler_signal_postcommit(self.credit, self.signal, false);
        // Match ordinary publication: literal custody retires after the Inbox
        // publication borrow, with its original installed entry already visible.
        drop(admissions);
        (retired, units)
    }
}

/// Destination-built parts for one system-task reply message.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSystemTaskReplyParts {
    pub(super) tag: erly_symbols::Atom,
    pub(super) result: ResidentSystemTaskReplyResult,
}

/// Destination-built parts for one selected call trace.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentCallTraceParts {
    pub(super) tracee: ResidentTraceIdentity,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    pub(super) shape: ResidentCallTraceShape,
}

/// Destination-built parts for one selected ordinary send trace.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSendTraceParts {
    pub(super) tracee: dreamvm_term::Pid,
    pub(super) target: Option<ResidentSendTraceTarget>,
    pub(super) operation: ResidentSendTraceOperation,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

/// Destination-built parts for one selected sequential SEND event.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceSendParts {
    pub(super) generation: Option<crate::SeqTraceGenerationStamp>,
    pub(super) last_count: i64,
    pub(super) serial: i64,
    pub(super) sender: dreamvm_resources::SeqTraceSender,
    pub(super) receiver: ResidentSeqTraceSendReceiver,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

/// Destination-built parts for one selected process-exit trace.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentExitTraceParts {
    pub(super) tracee: dreamvm_term::Pid,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

/// Destination-built parts for one sequential-trace receive event.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentSeqTraceReceiveParts {
    pub(super) generation: Option<crate::SeqTraceGenerationStamp>,
    pub(super) last_count: i64,
    pub(super) serial: i64,
    pub(super) sender: Option<dreamvm_resources::SeqTraceSender>,
    pub(super) receiver: ResidentSeqTraceEventTarget,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
}

pub(crate) trait ResidentBuiltTermParts: Sized {
    type Recipe;
    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe;
    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError>;
    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError>;
    fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        None
    }
}

impl ResidentBuiltTermParts for ResidentSystemTaskReplyParts {
    type Recipe = ResidentSystemTaskReplyRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentSystemTaskReplyRecipe::from_prepared_parts(roots, parts.tag, parts.result)
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetrySystemTaskReply {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::SystemTaskReplyPreparation
    }
}

impl ResidentBuiltTermParts for ResidentCallTraceParts {
    type Recipe = ResidentCallTraceRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentCallTraceRecipe::from_prepared_parts(
            roots,
            parts.tracee,
            parts.timestamp,
            parts.shape,
        )
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetryCallTrace {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::CallTracePreparation
    }
}

impl ResidentBuiltTermParts for ResidentSendTraceParts {
    type Recipe = ResidentSendTraceRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentSendTraceRecipe::from_prepared_parts(
            roots,
            parts.tracee,
            parts.target,
            parts.operation,
            parts.timestamp,
        )
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetrySendTrace {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::SendTracePreparation
    }
}

impl ResidentBuiltTermParts for ResidentSeqTraceSendParts {
    type Recipe = ResidentSeqTraceSendRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentSeqTraceSendRecipe::from_prepared_parts(
            roots,
            parts.last_count,
            parts.serial,
            parts.sender,
            parts.receiver,
            parts.timestamp,
        )
        .with_generation(parts.generation)
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetrySeqTraceSend {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::SeqTraceSendPreparation
    }

    fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.generation.clone()
    }
}

impl ResidentBuiltTermParts for ResidentExitTraceParts {
    type Recipe = ResidentExitTraceRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentExitTraceRecipe::from_prepared_parts(roots, parts.tracee, parts.timestamp)
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetryExitTrace {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::ExitTracePreparation
    }
}

impl ResidentBuiltTermParts for ResidentSeqTraceReceiveParts {
    type Recipe = ResidentSeqTraceReceiveRecipe;

    fn restore(roots: Vec<OwnedTerm>, parts: Self) -> Self::Recipe {
        ResidentSeqTraceReceiveRecipe::from_prepared_parts(
            roots,
            parts.last_count,
            parts.serial,
            parts.sender,
            parts.receiver,
            parts.timestamp,
        )
        .with_generation(parts.generation)
    }

    fn retry_failure<InventoryError>(
        failure: ResidentInboxPublicationRetry<InventoryError>,
        roots: Vec<OwnedTerm>,
        parts: Self,
    ) -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive {
            failure,
            recipe: Self::restore(roots, parts),
        }
    }

    fn fatal_failure<InventoryError>() -> ResidentInboxPublicationInstallFailure<InventoryError> {
        ResidentInboxPublicationInstallFailure::SeqTraceReceivePreparation
    }

    fn event_generation(&self) -> Option<crate::SeqTraceGenerationStamp> {
        self.generation.clone()
    }
}

/// Credit-validated destination build for one built-term message.
#[doc(hidden)]
#[must_use = "a prevalidated built-term publication must install or retire"]
pub struct PrevalidatedResidentBuiltTermPublication<Parts> {
    pub(super) reservation: InboxMessageInsertionReservation,
    pub(super) roots: Option<Vec<OwnedTerm>>,
    pub(super) plan: Option<PreparedTermBuildPlan>,
    pub(super) parts: Parts,
    pub(super) output: ExecutionWord,
    pub(super) _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl<Parts: std::fmt::Debug> std::fmt::Debug for PrevalidatedResidentBuiltTermPublication<Parts> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrevalidatedResidentBuiltTermPublication")
            .field("reservation", &self.reservation)
            .field("roots", &self.roots)
            .field("plan", &self.plan.is_some())
            .field("parts", &self.parts)
            .field("output", &self.output)
            .finish()
    }
}

/// Credit-validated destination build for one system-task reply message.
#[doc(hidden)]
pub type PrevalidatedResidentSystemTaskReplyPublication =
    PrevalidatedResidentBuiltTermPublication<ResidentSystemTaskReplyParts>;
/// Credit-validated destination build for one selected call-trace message.
#[doc(hidden)]
pub type PrevalidatedResidentCallTracePublication =
    PrevalidatedResidentBuiltTermPublication<ResidentCallTraceParts>;
/// Credit-validated destination build for one selected ordinary send-trace message.
#[doc(hidden)]
pub type PrevalidatedResidentSendTracePublication =
    PrevalidatedResidentBuiltTermPublication<ResidentSendTraceParts>;
/// Credit-validated destination build for one selected sequential SEND event.
#[doc(hidden)]
pub type PrevalidatedResidentSeqTraceSendPublication =
    PrevalidatedResidentBuiltTermPublication<ResidentSeqTraceSendParts>;
/// Credit-validated destination build for one selected process-exit trace message.
#[doc(hidden)]
pub type PrevalidatedResidentExitTracePublication =
    PrevalidatedResidentBuiltTermPublication<ResidentExitTraceParts>;
/// Credit-validated destination build for one sequential-trace receive event.
#[doc(hidden)]
pub type PrevalidatedResidentSeqTraceReceivePublication =
    PrevalidatedResidentBuiltTermPublication<ResidentSeqTraceReceiveParts>;

#[derive(Debug)]
pub(super) struct ResidentSignalPublicationCredit {
    pub(super) reservation: InboxPublicationReservation,
    after_signal_count: usize,
    pub(super) final_state: InboxPublicationSnapshot,
    pub(super) literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
    pub(super) accepted_placement: Option<SelectedMessagePlacement>,
}

#[derive(Debug)]
pub(super) enum SignalCreditReservationRejection {
    Reservation(ResidentInboxPublicationReservationRejection),
    Allocation(std::collections::TryReserveError),
    CounterOverflow,
}

#[derive(Debug)]
pub(super) enum MessageCreditReservationRejection {
    Reservation(ResidentInboxPublicationReservationRejection),
    Allocation(std::collections::TryReserveError),
    CounterOverflow,
}

/// Failure before one signal owns destination capacity or resident slots.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSignalPublicationPreparationError {
    /// Another candidate owns the inbox or its epoch space is exhausted.
    Reservation {
        /// Exact reservation rejection.
        rejection: ResidentInboxPublicationReservationRejection,
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// The selected signal deque rejected capacity.
    Allocation {
        /// Exact allocator rejection.
        error: std::collections::TryReserveError,
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// The process signal counter cannot represent another accepted signal.
    CounterOverflow {
        /// Unconsumed purpose recipe.
        recipe: ResidentSignalPublicationRecipe,
    },
}

impl ResidentSignalPublicationPreparationError {
    /// Recover the exact unconsumed recipe.
    pub fn into_recipe(self) -> ResidentSignalPublicationRecipe {
        match self {
            Self::Reservation { recipe, .. }
            | Self::Allocation { recipe, .. }
            | Self::CounterOverflow { recipe } => recipe,
        }
    }
}

#[derive(Debug)]
pub(super) enum ResidentIdentitySignalPublicationPreparationError {
    Reservation {
        rejection: ResidentInboxPublicationReservationRejection,
        signal: Signal,
    },
    Allocation {
        signal: Signal,
    },
    CounterOverflow {
        signal: Signal,
    },
}

impl ResidentIdentitySignalPublicationPreparationError {
    fn into_parts(self) -> (Option<ResidentInboxPublicationReservationRejection>, Signal) {
        match self {
            Self::Reservation { rejection, signal } => (Some(rejection), signal),
            Self::Allocation { signal } | Self::CounterOverflow { signal } => (None, signal),
        }
    }
}

/// Allocation-complete, unpublished resident mailbox transaction.
///
/// The destination owner mints both inert slots through [`crate::ResidentOps`].
/// Detached sources fill them through their canonical heap installer. A copied
/// arrival reads its original Inbox root at the front and keeps its coordinates
/// unchanged. No raw word or mutable slot is exposed.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared resident mailbox publication must install or retire"]
pub struct PreparedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    source: ResidentStagedMessageSource,
    payload: ExecutionWord,
    token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

#[derive(Debug)]
pub(super) struct ResidentInboxPublicationCredit {
    pub(super) reservation: InboxPublicationReservation,
    pub(super) after_counts: u64,
    pub(super) final_state: InboxPublicationSnapshot,
    pub(super) data_mode: InboxMessageDataMode,
    pub(super) accepted_placement: Option<SelectedMessagePlacement>,
    pub(super) priority_marker_scan: Option<InboxPriorityMessageMarkerScan>,
    pub(super) literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
}

/// Allocation-complete slot for one scheduler-built mailbox message.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a reserved mailbox insertion must publish or cancel"]
pub struct InboxMessageInsertionReservation {
    credit: ResidentInboxPublicationCredit,
    token: InboxMessageTokenPurpose,
    monitor_down: Option<ResidentMonitorDownMessageBox>,
    priority: bool,
    pub(super) root_count: usize,
}

/// One owner-local message reserved for direct final Inbox publication.
///
/// The payload stays inline in this carrier until a copied or existing owner
/// word is installed. Its exact Inbox lane, counters, and publication epoch are
/// already reserved, so publication needs no additional allocation.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prepared owner-local message must publish or cancel"]
pub struct PreparedOwnerLocalDirectMessage {
    payload: ExecutionWord,
    reservation: InboxMessageInsertionReservation,
    installed: bool,
    fragment_words: u32,
    fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedOwnerLocalDirectMessage {
    /// Exact bookmark available before the message is published.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        self.reservation.selected_message_bookmark()
    }

    /// Add a checked source-term reference to the prepublication marker scan.
    #[doc(hidden)]
    pub fn observe_priority_marker_reference(&mut self, reference: [u32; 3]) {
        self.reservation
            .observe_priority_marker_reference(reference);
    }

    /// Consume the one-root graph-copy result into its reserved final root.
    ///
    /// # Errors
    /// Returns the original result if it did not contain exactly one output.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete unpublished graph-copy result"
    )]
    pub fn install(
        &mut self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        let built = built.into_single_publication()?;
        let semantic_words = built.fragment_words();
        self.fragment_words = u32::try_from(semantic_words).unwrap_or(u32::MAX);
        let (fragment_span, admissions) = built.publish_into_with_fragment_span(&mut self.payload);
        self.fragment_span = fragment_span;
        self.reservation.credit.literal_area_admissions = admissions;
        self.installed = true;
        Ok(())
    }

    /// Install a word already validated in this process's live term scope.
    ///
    /// Self-send calls this inside the source scope's term-ref callback. No
    /// collection can move the word between validation and Inbox publication;
    /// the published slot then becomes another root of the same owner.
    #[doc(hidden)]
    pub fn install_existing_owner_word(&mut self, word: ExecutionWord) {
        assert!(!self.installed, "one direct Inbox root is installed once");
        self.payload = word;
        self.installed = true;
    }
}

/// One ordered alias signal reserved while its stopped Inbox stays borrowed.
#[doc(hidden)]
pub struct PreparedOwnerLocalAliasSignal<'inbox> {
    inbox: &'inbox mut Inbox,
    credit: ResidentSignalPublicationCredit,
    target: PreparedSignalTarget,
    data_mode: InboxMessageDataMode,
    pending_fragment_spans: usize,
    prepared_fragment_words: Option<u32>,
}

impl PreparedOwnerLocalAliasSignal<'_> {
    /// Reserve future matched-fragment custody for a copied alias payload.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "every reservation refusal takes the same allocation-free retry path"
    )]
    pub fn try_reserve_fragment_slot(&mut self, fragment_words: usize) -> Result<(), ()> {
        if self.prepared_fragment_words.is_some() {
            return Err(());
        }
        let fragment_words = u32::try_from(fragment_words).map_err(|_| ())?;
        let state = Inbox::ensure_fragment_state(&mut self.inbox.fragment_state)?;
        state
            .queued_fragment_words
            .checked_add(fragment_words)
            .ok_or(())?;
        let additional = state
            .queued_fragment_span_count
            .checked_add(self.pending_fragment_spans)
            .and_then(|count| count.checked_add(1))
            .ok_or(())?;
        state
            .matched_fragments
            .try_reserve(additional)
            .map_err(|_| ())?;
        self.prepared_fragment_words = Some(fragment_words);
        Ok(())
    }

    /// Install one copied payload and publish the original ordered alias signal.
    ///
    /// # Errors
    /// Returns the original result when it does not contain one output.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn publish(
        self,
        built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), dreamvm_gc::ProcessBuiltTerm> {
        let built = built.into_single_publication()?;
        let fragment_words = u32::try_from(built.fragment_words())
            .expect("the owner-local alias Fragment words were admitted before commit");
        let Self {
            inbox,
            mut credit,
            target,
            data_mode,
            prepared_fragment_words,
            pending_fragment_spans: _,
        } = self;
        let mut root = dreamvm_term::execution_word_proof().non_value();
        let (fragment_span, admissions) = built.publish_into_with_fragment_span(&mut root);
        credit.literal_area_admissions = admissions;
        assert!(
            fragment_words == 0 || fragment_span.is_some(),
            "fragment words retain their exact attached Fragment source"
        );
        assert_eq!(prepared_fragment_words.is_some(), fragment_span.is_some());
        if fragment_span.is_some() {
            assert_eq!(prepared_fragment_words, Some(fragment_words));
        }
        let mut signal = target.install([root, dreamvm_term::execution_word_proof().non_value()]);
        let Signal::AliasMsg { message_data, .. } = signal.as_mut() else {
            unreachable!("one owner-local alias preparation installs its alias signal")
        };
        message_data.data_mode = data_mode;
        message_data.fragment_words = fragment_words;
        message_data.fragment_span = fragment_span;
        credit.reservation.arm_postcommit();
        let (incident, priority_insert_count_units, literal_area_admissions) = inbox
            .publish_scheduler_resident_inbox_postcommit(
                SchedulerResidentInboxPostcommitPublication {
                    kind: SchedulerResidentInboxPostcommitKind::Signal { signal, credit },
                    retirement_incident: false,
                    _thread_bound: std::marker::PhantomData,
                },
            );
        assert_eq!(priority_insert_count_units, 0);
        assert!(!incident, "a lexical alias copy retires no imported source");
        drop(literal_area_admissions);
        Ok(())
    }
}

impl InboxMessageInsertionReservation {
    /// Identity of the message this exact reservation will publish.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        SelectedInboxMessageBookmark {
            priority: self.priority,
            epoch: self.credit.reservation.epoch,
        }
    }

    /// Retain imported literal-area claims through this reserved message's
    /// publication or cancellation.
    #[doc(hidden)]
    pub fn retain_literal_area_admissions(
        &mut self,
        admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody,
    ) {
        assert!(
            self.credit.literal_area_admissions.is_empty(),
            "one Inbox reservation retains literal-area custody once"
        );
        self.credit.literal_area_admissions = admissions;
    }

    /// Add a checked candidate-term reference to the prepublication marker
    /// scan. Nonpriority publications have no marker scan.
    #[doc(hidden)]
    pub fn observe_priority_marker_reference(&mut self, reference: [u32; 3]) {
        if let Some(scan) = &mut self.credit.priority_marker_scan {
            scan.observe_internal_reference(reference);
        }
    }
}

/// Credit-validated resident message awaiting its exact scheduler heap install.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a prevalidated resident message must install in its exact scheduler terminal"]
pub struct PrevalidatedResidentInboxPublication {
    credit: ResidentInboxPublicationCredit,
    pub(super) source: ResidentStagedMessageSource,
    pub(super) payload: ExecutionWord,
    pub(super) token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PrevalidatedResidentInboxPublication {
    /// Add a checked source-term reference to the prepublication marker scan.
    #[doc(hidden)]
    pub fn observe_priority_marker_reference(&mut self, reference: [u32; 3]) {
        if let Some(scan) = &mut self.credit.priority_marker_scan {
            scan.observe_internal_reference(reference);
        }
    }
}

/// Installed inbox payload owned only by the scheduler's mandatory terminal.
#[derive(Debug)]
#[allow(
    clippy::large_enum_variant,
    reason = "the scheduler terminal owns the original message or signal inline without another allocation"
)]
pub(super) enum SchedulerResidentInboxPostcommitKind {
    Message {
        entry: InboxEntry,
        credit: ResidentInboxPublicationCredit,
        priority: bool,
        from: Option<dreamvm_resources::SelectedMessageFrom>,
        event_generation: Option<crate::SeqTraceGenerationStamp>,
        same_owner_arrival: Option<SameOwnerInboxArrival>,
    },
    Signal {
        signal: Box<Signal>,
        credit: ResidentSignalPublicationCredit,
    },
}

/// Owner-qualified postcommit carrier for one mandatory inbox publication.
///
/// Rust visibility requires this token to cross from `dreamvm-process` into
/// the scheduler crate. Its sole caller is source-guarded to the private
/// active-resident terminal. It is not cloneable and exposes no payload. Drop
/// before publication fails closed while retaining the active inbox epoch, so
/// no later reservation can overtake an irreversible heap commit.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a committed resident inbox publication must publish before the scheduler terminal returns"]
pub struct SchedulerResidentInboxPostcommitPublication {
    pub(super) kind: SchedulerResidentInboxPostcommitKind,
    pub(super) retirement_incident: bool,
    pub(super) _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl SchedulerResidentInboxPostcommitPublication {
    /// Borrow a staged message's exact source identity before publication.
    #[doc(hidden)]
    pub fn selected_message_from(&self) -> Option<&dreamvm_resources::SelectedMessageFrom> {
        match &self.kind {
            SchedulerResidentInboxPostcommitKind::Message { from, .. } => from.as_ref(),
            SchedulerResidentInboxPostcommitKind::Signal { .. } => None,
        }
    }

    /// Identify the exact message that this carrier will append.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> Option<SelectedInboxMessageBookmark> {
        let SchedulerResidentInboxPostcommitKind::Message {
            entry:
                InboxEntry::Message {
                    publication_epoch: Some(epoch),
                    ..
                },
            priority,
            from: Some(_),
            ..
        } = &self.kind
        else {
            return None;
        };
        Some(SelectedInboxMessageBookmark {
            priority: *priority,
            epoch: *epoch,
        })
    }
}

/// Exact inbox authority for one allocation-complete postcommit publication.
///
/// The reservation and prevalidation phases retain no inbox borrow, so the
/// scheduler may construct its complete root inventory and commit the heap
/// install. Only then does it bind the opaque postcommit carrier back to the
/// exact process inbox. Consuming this session performs the no-error queue
/// publication while the mutable inbox authority remains unforgeable.
#[doc(hidden)]
#[must_use = "a prepared postcommit inbox publication must publish before the scheduler terminal returns"]
pub struct PreparedSchedulerResidentInboxPostcommitPublication<'inbox> {
    inbox: &'inbox mut Inbox,
    publication: SchedulerResidentInboxPostcommitPublication,
}

impl PreparedSchedulerResidentInboxPostcommitPublication<'_> {
    /// Publish the installed message or signal without allocation or failure.
    #[doc(hidden)]
    pub fn publish(self) -> (bool, u64) {
        let Self { inbox, publication } = self;
        let (incident, priority_insert_count_units, literal_area_admissions) =
            inbox.publish_scheduler_resident_inbox_postcommit(publication);
        // The inbox has appended the original word, or canceled it after
        // dropping its unqueued entry. Release source admission after the
        // mutable publication authority has returned.
        drop(literal_area_admissions);
        (incident, priority_insert_count_units)
    }
}

/// Temporary reason a guarded staged front could not enter its destination.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationRetry<InventoryError> {
    /// The destination retains an encode read claim; the original recipe is unchanged.
    EncodeFenced,
    /// The complete holder inventory was temporarily unavailable.
    Inventory(InventoryError),
    /// Exact root scratch could not be reserved before source transit.
    RootScratchAllocation,
}

/// One brand-validated selected staged entry awaiting its holder inventory.
#[derive(Debug)]
#[doc(hidden)]
pub enum PrevalidatedResidentStagedPublication {
    /// Detached mailbox payload and token cohort.
    Message(PrevalidatedResidentInboxPublication),
    /// Destination-built resident signal recipe.
    Signal(PrevalidatedResidentSignalPublication),
    /// Rootless identity-only signal.
    Identity(PrevalidatedResidentSignalPublication),
    /// Destination-built system-task reply message.
    SystemTaskReply(PrevalidatedResidentSystemTaskReplyPublication),
    /// Destination-built selected call-trace message.
    CallTrace(PrevalidatedResidentCallTracePublication),
    /// Destination-built selected ordinary send-trace message.
    SendTrace(PrevalidatedResidentSendTracePublication),
    /// Destination-built selected sequential SEND event.
    SeqTraceSend(PrevalidatedResidentSeqTraceSendPublication),
    /// Destination-built selected process-exit trace message.
    ExitTrace(PrevalidatedResidentExitTracePublication),
    /// Destination-built sequential-trace receive event.
    SeqTraceReceive(PrevalidatedResidentSeqTraceReceivePublication),
    /// Destination-prevalidated request retaining its exact false reply.
    SystemTaskRequest {
        publication: PrevalidatedResidentSignalPublication,
        failure: Option<Box<crate::PreparedResidentSignalDelivery>>,
    },
}

impl PrevalidatedResidentStagedPublication {
    /// Mailbox mode captured by the original message admission.
    /// Later mode changes do not change this message's heap-fit policy.
    #[doc(hidden)]
    pub fn message_data_mode(&self) -> Option<InboxMessageDataMode> {
        match self {
            Self::Message(publication) => Some(publication.credit.data_mode),
            _ => None,
        }
    }

    /// Whether consuming this front may commit priority-message marker work.
    #[doc(hidden)]
    pub fn requires_priority_marker_count_storage(&self) -> bool {
        matches!(
            self,
            Self::Message(publication)
                if publication.credit.priority_marker_scan.is_some()
        )
    }
}

/// Failure before one selected staged front enters source transit.
#[doc(hidden)]
pub enum ResidentStagedPublicationPreparationFailure {
    /// Temporary recipe storage rejection retained the exact entry.
    Retry(StagedEntry),
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal(StagedEntry),
}

/// Why a native holder could not consume one selected staged front.
#[doc(hidden)]
pub enum ResidentRootlessStagedPublicationPreparationFailure {
    /// A rooted message or recipe remains ordered until a rooted holder runs.
    Rooted,
    /// A permanent brand, counter, or source invariant rejected the entry.
    Fatal,
}

/// Precommit failure from the sole scheduler-owned resident inbox installer.
#[derive(Debug)]
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "pretransit retry variants retain the exact move-only source needed to restore the producer front"
)]
pub enum ResidentInboxPublicationInstallFailure<InventoryError> {
    /// No source entered transit; restore this exact message at producer front.
    RetryMessage {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original staged owner with its reservation cancelled.
        message: ResidentStagedMessage,
    },
    /// No source entered transit; restore this exact signal at producer front.
    RetrySignal {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original staged recipe with its reservation cancelled.
        recipe: ResidentSignalPublicationRecipe,
    },
    /// No source entered transit; restore this exact reply at producer front.
    RetrySystemTaskReply {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSystemTaskReplyRecipe,
    },
    /// No source entered transit; restore this exact call trace at front.
    RetryCallTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentCallTraceRecipe,
    },
    /// No source entered transit; restore this exact send trace at front.
    RetrySendTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSendTraceRecipe,
    },
    /// No source entered transit; restore this exact seq SEND at front.
    RetrySeqTraceSend {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSeqTraceSendRecipe,
    },
    /// No source entered transit; restore this exact exit trace at front.
    RetryExitTrace {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentExitTraceRecipe,
    },
    /// No source entered transit; restore this exact receive trace at front.
    RetrySeqTraceReceive {
        /// Exact temporary blocker.
        failure: ResidentInboxPublicationRetry<InventoryError>,
        /// Original destination-build recipe.
        recipe: ResidentSeqTraceReceiveRecipe,
    },
    /// The message source or term domain was permanently invalid.
    MessagePreparation,
    /// The signal source, arity, atom, or term domain was permanently invalid.
    SignalPreparation,
    /// The system-task reply source or term build was permanently invalid.
    SystemTaskReplyPreparation,
    /// The call-trace term build was permanently invalid.
    CallTracePreparation,
    /// The ordinary send-trace source or term build was permanently invalid.
    SendTracePreparation,
    /// The sequential SEND source or term build was permanently invalid.
    SeqTraceSendPreparation,
    /// The exit-trace source or term build was permanently invalid.
    ExitTracePreparation,
    /// The receive-trace source or term build was permanently invalid.
    SeqTraceReceivePreparation,
    /// The prepared source rejected after entering its one-way transit.
    Install(RegionSetFragmentInstallFailure),
}

pub(super) fn restore_prevalidated_message(
    credit: ResidentInboxPublicationCredit,
    source: ResidentStagedMessageSource,
    token: ResidentInboxMsgToken,
    priority: bool,
    from: dreamvm_resources::SelectedMessageFrom,
) -> ResidentStagedMessage {
    let accepted_placement = credit.accepted_placement;
    drop(credit);
    let token = match token {
        ResidentInboxMsgToken::Undefined => ResidentStagedSeqTrace::Preserve,
        ResidentInboxMsgToken::Nil => ResidentStagedSeqTrace::Reset,
        ResidentInboxMsgToken::Token(token) => ResidentStagedSeqTrace::Live(token.metadata),
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("a staged user message cannot carry monitor-DOWN metadata")
        }
    };
    ResidentStagedMessage {
        source,
        token,
        priority,
        from,
        accepted_placement,
    }
}

pub(super) fn restore_prevalidated_signal(
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
) -> ResidentSignalPublicationRecipe {
    let accepted_placement = credit.accepted_placement;
    drop(credit);
    ResidentSignalPublicationRecipe {
        roots,
        kind: target.into_recipe_kind(),
        accepted_placement,
    }
}

pub(super) fn restore_prepared_message(
    publication: PreparedResidentInboxPublication,
) -> ResidentStagedMessage {
    let PreparedResidentInboxPublication {
        credit,
        source,
        payload: _,
        token,
        priority,
        from,
        _thread_bound: _,
    } = publication;
    restore_prevalidated_message(credit, source, token, priority, from)
}

pub(super) fn restore_prepared_signal(
    publication: PreparedResidentSignalPublication,
) -> ResidentSignalPublicationRecipe {
    let PreparedResidentSignalPublication {
        credit,
        roots,
        target,
        _thread_bound: _,
    } = publication;
    restore_prevalidated_signal(credit, roots, target)
}

pub(super) fn restore_identity_signal(
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
) -> Signal {
    drop(credit);
    assert!(
        roots.is_none(),
        "an identity publication retains no term roots"
    );
    let PreparedSignalTarget::Zero { storage: _, signal } = target else {
        unreachable!("an identity publication retains one scalar target")
    };
    signal
}

pub(super) fn restore_prevalidated_built_term<Parts: ResidentBuiltTermParts>(
    publication: PrevalidatedResidentBuiltTermPublication<Parts>,
) -> Parts::Recipe {
    let PrevalidatedResidentBuiltTermPublication {
        reservation,
        roots,
        plan,
        parts,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled built term retains its semantic plan"));
    Parts::restore(
        roots.expect("an uninstalled built term retains its roots"),
        parts,
    )
}

pub(super) fn restore_prevalidated_system_task_reply(
    publication: PrevalidatedResidentSystemTaskReplyPublication,
) -> ResidentSystemTaskReplyRecipe {
    restore_prevalidated_built_term(publication)
}

pub(super) fn restore_prevalidated_call_trace(
    publication: PrevalidatedResidentCallTracePublication,
) -> ResidentCallTraceRecipe {
    restore_prevalidated_built_term(publication)
}

pub(super) fn restore_prevalidated_send_trace(
    publication: PrevalidatedResidentSendTracePublication,
) -> ResidentSendTraceRecipe {
    restore_prevalidated_built_term(publication)
}

pub(super) fn restore_prevalidated_seq_trace_send(
    publication: PrevalidatedResidentSeqTraceSendPublication,
) -> ResidentSeqTraceSendRecipe {
    restore_prevalidated_built_term(publication)
}

pub(super) fn restore_prevalidated_exit_trace(
    publication: PrevalidatedResidentExitTracePublication,
) -> ResidentExitTraceRecipe {
    restore_prevalidated_built_term(publication)
}

pub(super) fn restore_prevalidated_seq_trace_receive(
    publication: PrevalidatedResidentSeqTraceReceivePublication,
) -> ResidentSeqTraceReceiveRecipe {
    restore_prevalidated_built_term(publication)
}

impl PrevalidatedResidentStagedPublication {
    /// Recover the exact uninstalled producer entry.
    #[doc(hidden)]
    pub fn into_staged_entry(self) -> StagedEntry {
        match self {
            Self::Message(publication) => {
                let PrevalidatedResidentInboxPublication {
                    credit,
                    source,
                    payload: _,
                    token,
                    priority,
                    from,
                    _thread_bound: _,
                } = publication;
                StagedEntry::ResidentMessage(restore_prevalidated_message(
                    credit, source, token, priority, from,
                ))
            }
            Self::Signal(publication) => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(
                    restore_prevalidated_signal(credit, roots, target),
                )))
            }
            Self::Identity(publication) => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
                    restore_identity_signal(credit, roots, target),
                )))
            }
            Self::SystemTaskReply(publication) => StagedEntry::ResidentSystemTaskReply(Box::new(
                restore_prevalidated_system_task_reply(publication),
            )),
            Self::CallTrace(publication) => StagedEntry::ResidentCallTrace(Box::new(
                restore_prevalidated_call_trace(publication),
            )),
            Self::SendTrace(publication) => StagedEntry::ResidentSendTrace(Box::new(
                restore_prevalidated_send_trace(publication),
            )),
            Self::SeqTraceSend(publication) => StagedEntry::ResidentSeqTraceSend(Box::new(
                restore_prevalidated_seq_trace_send(publication),
            )),
            Self::ExitTrace(publication) => StagedEntry::ResidentExitTrace(Box::new(
                restore_prevalidated_exit_trace(publication),
            )),
            Self::SeqTraceReceive(publication) => StagedEntry::ResidentSeqTraceReceive(Box::new(
                restore_prevalidated_seq_trace_receive(publication),
            )),
            Self::SystemTaskRequest {
                publication,
                failure,
            } => {
                let PrevalidatedResidentSignalPublication {
                    credit,
                    roots,
                    target,
                    _thread_bound: _,
                } = publication;
                StagedEntry::ResidentSystemTaskRequest {
                    signal: Box::new(StagedSignal::from_resident_recipe(
                        restore_prevalidated_signal(credit, roots, target),
                    )),
                    failure,
                }
            }
        }
    }

    /// Separate a system-task fallback from the destination installer.
    #[doc(hidden)]
    pub fn into_selected_system_task_install_parts(
        self,
    ) -> (Self, Option<crate::PreparedResidentSignalDelivery>) {
        match self {
            Self::SystemTaskRequest {
                publication,
                failure,
            } => (Self::Signal(publication), failure.map(|failure| *failure)),
            publication => (publication, None),
        }
    }
}

impl PrevalidatedResidentInboxPublication {
    /// Install the coupled payload and label with a nonmoving owned fit or a
    /// complete-root guarded fallback.
    /// The original receiver supplies its fit for this stopped installation;
    /// an off-heap arrival supplies `None`. Same-owner arrivals do not copy and
    /// preserve their original objects regardless of this incoming fit.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        self.install_for_scheduler_terminal_with_fragment_slot(
            heap,
            lease,
            incoming_message_allocation,
            atoms,
            admit,
            || Ok(()),
        )
    }

    /// Install an owned message while preadmitting matched-fragment custody
    /// only when its prepared copy selects Fragment placement.
    ///
    /// # Errors
    /// Returns the exact message and temporary blocker for retry, or a
    /// preparation/install failure when the staged source cannot be accepted.
    ///
    /// # Panics
    /// Panics if a prevalidated inventory refusal no longer retains its source.
    #[allow(
        clippy::result_large_err,
        reason = "retry failures carry the original move-only staged source without allocating"
    )]
    pub fn install_for_scheduler_terminal_with_fragment_slot<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        incoming_message_allocation: Option<dreamvm_term::RegionSetIncomingMessageAllocation>,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
        mut reserve_fragment_slot_callback: impl FnMut() -> Result<
            (),
            dreamvm_term::RegionSetTermBuildRejection,
        >,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            mut credit,
            source,
            mut payload,
            mut token,
            priority,
            from,
            _thread_bound: _,
        } = self;
        let incoming_message_allocation = if credit
            .accepted_placement
            .is_some_and(SelectedMessagePlacement::forces_fragment)
        {
            Some(dreamvm_term::RegionSetIncomingMessageAllocation::new(0))
        } else {
            incoming_message_allocation
        };
        let same_owner_arrival = match &source {
            ResidentStagedMessageSource::SameOwner(arrival) => Some(arrival.clone()),
            _ => None,
        };
        let fragment_slot_reservation_refused = std::cell::Cell::new(false);
        let mut reserve_fragment_slot = || match reserve_fragment_slot_callback() {
            Ok(()) => Ok(()),
            Err(rejection) => {
                fragment_slot_reservation_refused.set(true);
                Err(rejection)
            }
        };
        let mut fragment_words = 0usize;
        let mut fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan> = None;
        let mut literal_area_admissions = dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default();
        let mut marker_scan = credit.priority_marker_scan;
        let retirement_incident = match source {
            ResidentStagedMessageSource::PortableSmall(small) => {
                if !matches!(token, ResidentInboxMsgToken::Nil) {
                    return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                }
                let fast_install = {
                    let mut ref_event = |reference| {
                        if let Some(scan) = &mut marker_scan {
                            scan.observe_internal_reference(reference);
                        }
                    };
                    heap.try_install_portable_small_message_with_fragment_slot(
                        lease,
                        &small,
                        incoming_message_allocation,
                        &mut reserve_fragment_slot,
                        priority.then_some(&mut ref_event as &mut dyn FnMut([u32; 3])),
                    )
                };
                match fast_install {
                    Ok(Some(built)) => {
                        fragment_words = built.fragment_words();
                        let (span, admissions) =
                            built.publish_into_with_fragment_span(&mut payload);
                        fragment_span = span;
                        literal_area_admissions = admissions;
                        credit.priority_marker_scan = marker_scan;
                        false
                    }
                    Ok(None) => {
                        let prepared_plan = match small.prepare_plan() {
                            Ok(plan) => plan,
                            Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                                return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                    failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                    message: restore_prevalidated_message(
                                        credit,
                                        ResidentStagedMessageSource::PortableSmall(small),
                                        token,
                                        priority,
                                        from,
                                    ),
                                });
                            }
                            Err(_) => {
                                return Err(
                                    ResidentInboxPublicationInstallFailure::MessagePreparation,
                                );
                            }
                        };
                        let mut roots = Some(Vec::new());
                        let mut plan = Some(prepared_plan);
                        let installer = match heap.prepare_guarded_owned_term_term_build(
                            lease,
                            &mut roots,
                            &mut plan,
                            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                            admit,
                        ) {
                            Ok(installer) => installer,
                            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(
                                failure,
                            )) => {
                                return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                                    message: restore_prevalidated_message(
                                        credit,
                                        ResidentStagedMessageSource::PortableSmall(small),
                                        token,
                                        priority,
                                        from,
                                    ),
                                });
                            }
                            Err(
                                refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced),
                            ) => {
                                return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                    failure: if matches!(
                                        refusal,
                                        ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced
                                    ) {
                                        ResidentInboxPublicationRetry::EncodeFenced
                                    } else {
                                        ResidentInboxPublicationRetry::RootScratchAllocation
                                    },
                                    message: restore_prevalidated_message(
                                        credit,
                                        ResidentStagedMessageSource::PortableSmall(small),
                                        token,
                                        priority,
                                        from,
                                    ),
                                });
                            }
                            Err(_) => {
                                return Err(
                                    ResidentInboxPublicationInstallFailure::MessagePreparation,
                                );
                            }
                        };
                        marker_scan = credit.priority_marker_scan;
                        let guarded_install = {
                            let mut ref_event = |reference| {
                                if let Some(scan) = &mut marker_scan {
                                    scan.observe_internal_reference(reference);
                                }
                            };
                            installer
                                .into_installer()
                                .with_incoming_message_allocation(incoming_message_allocation)
                                .install_message_with_fragment_slot_and_ref_events(
                                    &mut reserve_fragment_slot,
                                    priority.then_some(&mut ref_event as &mut dyn FnMut([u32; 3])),
                                )
                        };
                        let commit = match guarded_install {
                            Ok(commit) => commit,
                            Err(failure) => {
                                if fragment_slot_reservation_refused.get()
                                    && !failure.retirement_incident
                                {
                                    return Err(
                                        ResidentInboxPublicationInstallFailure::RetryMessage {
                                            failure:
                                                ResidentInboxPublicationRetry::RootScratchAllocation,
                                            message: restore_prevalidated_message(
                                                credit,
                                                ResidentStagedMessageSource::PortableSmall(small),
                                                token,
                                                priority,
                                                from,
                                            ),
                                        },
                                    );
                                }
                                return Err(ResidentInboxPublicationInstallFailure::Install(
                                    failure,
                                ));
                            }
                        };
                        let (built, _objects, _words, retirement_incident) = commit.into_parts();
                        let built = built.into_single_publication().map_err(|_| {
                            ResidentInboxPublicationInstallFailure::MessagePreparation
                        })?;
                        fragment_words = built.fragment_words();
                        let (span, admissions) =
                            built.publish_into_with_fragment_span(&mut payload);
                        fragment_span = span;
                        literal_area_admissions = admissions;
                        credit.priority_marker_scan = marker_scan;
                        retirement_incident
                    }
                    Err(dreamvm_gc::PortableSmallMessageInstallError::Install(failure)) => {
                        return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                    }
                    Err(refusal) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: match refusal {
                                dreamvm_gc::PortableSmallMessageInstallError::EncodeFenced =>
                                    ResidentInboxPublicationRetry::EncodeFenced,
                                dreamvm_gc::PortableSmallMessageInstallError::FragmentSlotRefused =>
                                    ResidentInboxPublicationRetry::RootScratchAllocation,
                                dreamvm_gc::PortableSmallMessageInstallError::Install(_) => unreachable!(),
                            },
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::PortableSmall(small),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                }
            }
            ResidentStagedMessageSource::NativeRecipe(recipe) => 'install_recipe: {
                // These recipes construct receiver-owned values. The incoming
                // graph-copy hint does not require a moving root admission
                // when their original nonmoving cursor already fits.
                if !priority {
                    match recipe.try_build_young_timeout(heap, atoms) {
                        Ok(Some(built)) => {
                            built.publish_into(&mut payload);
                            break 'install_recipe false;
                        }
                        Err(RegionSetTermBuildRejection::EncodeFenced) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                failure: ResidentInboxPublicationRetry::EncodeFenced,
                                message: restore_prevalidated_message(
                                    credit,
                                    ResidentStagedMessageSource::NativeRecipe(recipe),
                                    token,
                                    priority,
                                    from,
                                ),
                            });
                        }
                        // Capacity, identity and atom misses retain the ordinary
                        // complete-root transaction and its exact retry source.
                        Ok(None) | Err(_) => {}
                    }
                }
                let source = ResidentStagedMessageSource::NativeRecipe(recipe.clone());
                let prepared_plan = match (*recipe).prepare_plan() {
                    Ok(plan) => plan,
                    Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                            message: restore_prevalidated_message(
                                credit, source, token, priority, from,
                            ),
                        });
                    }
                    Err(_) => {
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                };
                let mut roots = Some(Vec::new());
                let mut plan = Some(prepared_plan);
                let installer = match heap.prepare_guarded_owned_term_term_build(
                    lease, &mut roots, &mut plan,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()), admit,
                ) {
                    Ok(installer) => installer,
                    Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::Inventory(failure),
                            message: restore_prevalidated_message(credit, source, token, priority, from),
                        });
                    }
                    Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                        | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                                ResidentInboxPublicationRetry::EncodeFenced
                            } else { ResidentInboxPublicationRetry::RootScratchAllocation },
                            message: restore_prevalidated_message(credit, source, token, priority, from),
                        });
                    }
                    Err(_) => return Err(ResidentInboxPublicationInstallFailure::MessagePreparation),
                };
                let commit = installer
                    .install()
                    .map_err(ResidentInboxPublicationInstallFailure::Install)?;
                let (mut built, _objects, _words, retirement_incident) = commit.into_parts();
                literal_area_admissions = built.take_literal_area_admission_custody();
                built.publish_into(&mut payload);
                if priority {
                    match heap.with_term_ref(payload, |term| {
                        term.visit_internal_refs(|reference| {
                            if let Some(scan) = &mut marker_scan {
                                scan.observe_internal_reference(reference);
                            }
                        })
                    }) {
                        Ok(Ok(())) => {}
                        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                message: restore_prevalidated_message(
                                    credit, source, token, priority, from,
                                ),
                            });
                        }
                        Err(_) | Ok(Err(_)) => {
                            return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                        }
                    }
                }
                retirement_incident
            }
            ResidentStagedMessageSource::SameOwner(arrival) => {
                if !matches!(token, ResidentInboxMsgToken::Nil) {
                    return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                }
                if priority {
                    match heap.with_term_ref(payload, |term| {
                        term.visit_internal_refs(|reference| {
                            if let Some(scan) = &mut marker_scan {
                                scan.observe_internal_reference(reference);
                            }
                        })
                    }) {
                        Ok(Ok(())) => {}
                        Ok(Err(dreamvm_term::RegionSetTermProjectionRejection::Allocation)) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                message: restore_prevalidated_message(
                                    credit,
                                    ResidentStagedMessageSource::SameOwner(arrival),
                                    token,
                                    priority,
                                    from,
                                ),
                            });
                        }
                        Err(_) | Ok(Err(_)) => {
                            return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                        }
                    }
                } else if heap.with_term_ref(payload, |_| ()).is_err() {
                    return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                }
                false
            }
            ResidentStagedMessageSource::Owned(roles) => {
                let mut roles = Some(roles);
                let owner_nil = heap.nil();
                let mut outputs = [owner_nil; 2];
                let root_count = 1 + usize::from(token.live_label().is_some());
                let fast_install = {
                    let mut ref_event = |reference| {
                        if let Some(scan) = &mut marker_scan {
                            scan.observe_internal_reference(reference);
                        }
                    };
                    heap.try_install_nonmoving_incoming_message_batch_with_fragment_slot_and_ref_events(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        incoming_message_allocation,
                        &mut outputs[..root_count],
                        &mut reserve_fragment_slot,
                        priority.then_some(&mut ref_event as &mut dyn FnMut([u32; 3])),
                    )
                };
                let mut commit = match fast_install {
                    Ok(Ok(Some(commit))) => commit,
                    Ok(Ok(None)) => {
                        let installer = match heap.prepare_guarded_owned_term_import_batch_install(
                    lease,
                    &mut roles,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    &mut outputs[..root_count],
                    admit,
                ) {
                    Ok(installer) => installer,
                    Err(
                        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory(
                            failure,
                        ),
                    ) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: ResidentInboxPublicationRetry::Inventory(failure),
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::Owned(
                                    roles.expect("inventory rejection retains the owned source"),
                                ),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                    Err(refusal @ (ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced)) => {
                        return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                            failure: if matches!(refusal, ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                            message: restore_prevalidated_message(
                                credit,
                                ResidentStagedMessageSource::Owned(
                                    roles.expect("scratch rejection retains the owned source"),
                                ),
                                token,
                                priority,
                                from,
                            ),
                        });
                    }
                    Err(
                        ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain(_)
                        | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(_)
                        | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                            ..
                        },
                    ) => {
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                };
                        marker_scan = credit.priority_marker_scan;
                        let guarded_install = {
                            let mut ref_event = |reference| {
                                if let Some(scan) = &mut marker_scan {
                                    scan.observe_internal_reference(reference);
                                }
                            };
                            installer
                                .with_incoming_message_allocation(incoming_message_allocation)
                                .install_import_batch_with_fragment_slot_and_ref_events(
                                    &mut reserve_fragment_slot,
                                    priority.then_some(&mut ref_event as &mut dyn FnMut([u32; 3])),
                                )
                        };
                        match guarded_install {
                            Ok(commit) => commit,
                            Err(failure) => {
                                if fragment_slot_reservation_refused.get()
                                    && !failure.retirement_incident
                                    && let Some(roles) = roles.take()
                                {
                                    return Err(
                                        ResidentInboxPublicationInstallFailure::RetryMessage {
                                            failure:
                                                ResidentInboxPublicationRetry::RootScratchAllocation,
                                            message: restore_prevalidated_message(
                                                credit,
                                                ResidentStagedMessageSource::Owned(roles),
                                                token,
                                                priority,
                                                from,
                                            ),
                                        },
                                    );
                                }
                                return Err(ResidentInboxPublicationInstallFailure::Install(
                                    failure,
                                ));
                            }
                        }
                    }
                    Ok(Err(failure)) => {
                        if fragment_slot_reservation_refused.get()
                            && !failure.retirement_incident
                            && let Some(roles) = roles.take()
                        {
                            return Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                message: restore_prevalidated_message(
                                    credit,
                                    ResidentStagedMessageSource::Owned(roles),
                                    token,
                                    priority,
                                    from,
                                ),
                            });
                        }
                        return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                    }
                    Err(_) => {
                        return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                    }
                };
                payload = outputs[0];
                if let Some(label) = token.live_label_mut() {
                    *label = outputs[1];
                }
                fragment_words = commit.fragment_words;
                fragment_span = commit.fragment_span;
                literal_area_admissions =
                    dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(std::mem::take(
                        &mut commit.literal_area_admissions,
                    ));
                credit.priority_marker_scan = marker_scan;
                commit.retirement_incident
            }
        };
        credit.priority_marker_scan = marker_scan;
        credit.literal_area_admissions = literal_area_admissions;
        let publication_epoch = credit.reservation.epoch;
        let data_mode = credit.data_mode;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: payload,
                    token,
                    publication_epoch: Some(publication_epoch),
                    source_signal_epoch: None,
                    data_mode,
                    fragment_words: u32::try_from(fragment_words).unwrap_or(u32::MAX),
                    fragment_span,
                },
                priority,
                from: Some(from),
                event_generation: None,
                same_owner_arrival,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

#[allow(private_bounds)]
impl<Parts: ResidentBuiltTermParts> PrevalidatedResidentBuiltTermPublication<Parts> {
    /// Build and install one destination-built event under the tracer's complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            reservation,
            mut roots,
            mut plan,
            parts,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut roots,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(Parts::retry_failure(
                    ResidentInboxPublicationRetry::Inventory(failure),
                    roots.expect("an uninstalled built-term event retains its roots"),
                    parts,
                ));
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(Parts::retry_failure(
                    if matches!(
                        refusal,
                        ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced
                    ) {
                        ResidentInboxPublicationRetry::EncodeFenced
                    } else {
                        ResidentInboxPublicationRetry::RootScratchAllocation
                    },
                    roots.expect("an uninstalled built-term event retains its roots"),
                    parts,
                ));
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(Parts::fatal_failure());
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (mut built, _objects, _words, retirement_incident) = commit.into_parts();
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut output);
        let InboxMessageInsertionReservation {
            mut credit,
            token,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        debug_assert_eq!(root_count, 1);
        debug_assert!(matches!(token, InboxMessageTokenPurpose::Preserve));
        assert!(
            monitor_down.is_none(),
            "a built-term publication cannot consume monitor-DOWN reservation authority"
        );
        credit.literal_area_admissions = literal_area_admissions;
        let publication_epoch = credit.reservation.epoch;
        let data_mode = credit.data_mode;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    source_signal_epoch: None,
                    data_mode,
                    fragment_words: 0,
                    fragment_span: None,
                },
                priority,
                from: None,
                event_generation: parts.event_generation(),
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSignalPublication {
    #[cfg(test)]
    #[allow(clippy::result_large_err)]
    pub(super) fn into_rootless(self) -> Result<PrevalidatedRootlessSignalPublication, Self> {
        let Self {
            credit,
            roots,
            target,
            _thread_bound: _,
        } = self;
        match (roots, target) {
            (None, PreparedSignalTarget::Zero { storage, signal }) => Ok(
                PrevalidatedRootlessSignalPublication::new(credit, storage, signal),
            ),
            (roots, target) => Err(Self {
                credit,
                roots,
                target,
                _thread_bound: std::marker::PhantomData,
            }),
        }
    }

    /// Install zero, one, or two signal roles under one complete inventory.
    ///
    /// # Errors
    ///
    /// Returns the exact source recipe for retry if inventory admission or
    /// root scratch allocation fails before transit. Invalid source or term
    /// preparation and failures after source transit return terminal rejections.
    ///
    /// # Panics
    ///
    /// Panics if a rejected preparation fails to retain its promised source
    /// owner, or a prevalidated publication loses its exact destination layout.
    #[allow(
        clippy::result_large_err,
        reason = "pretransit rejection returns the unchanged move-only source recipe without another allocation"
    )]
    pub fn install_for_scheduler_terminal<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        assert!(
            !self
                .credit
                .accepted_placement
                .is_some_and(SelectedMessagePlacement::forces_fragment),
            "selected aliases require their Fragment reservation"
        );
        self.install_for_scheduler_terminal_with_fragment_slot(heap, lease, atoms, admit, || Ok(()))
    }

    /// Install a signal with its selected message Fragment reservation.
    #[doc(hidden)]
    #[allow(clippy::result_large_err)]
    pub fn install_for_scheduler_terminal_with_fragment_slot<'roots, InventoryError>(
        self,
        heap: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        admit: impl for<'scan> FnOnce(
            &mut ProcessRegionRootAdmission<'scan>,
        ) -> Result<Rootset<'roots>, InventoryError>,
        mut reserve_fragment_slot: impl FnMut() -> Result<(), dreamvm_term::RegionSetTermBuildRejection>,
    ) -> Result<
        SchedulerResidentInboxPostcommitPublication,
        ResidentInboxPublicationInstallFailure<InventoryError>,
    > {
        let Self {
            mut credit,
            roots: owned,
            target,
            _thread_bound: _,
        } = self;
        let root_count = target.root_count();
        let mut retirement_incident = false;
        let fragment_slot_refused = std::cell::Cell::new(false);
        let mut reserve_fragment_slot = || match reserve_fragment_slot() {
            Ok(()) => Ok(()),
            Err(rejection) => {
                fragment_slot_refused.set(true);
                Err(rejection)
            }
        };
        let mut fragment_words = 0;
        let mut fragment_span = None;
        let owner_nil = heap.nil();
        let mut outputs = [owner_nil; 2];
        if let Some(owned) = owned {
            let owned = match owned {
                ResidentSignalOwnedRoots::Cohort(cohort)
                    if credit
                        .accepted_placement
                        .is_some_and(SelectedMessagePlacement::forces_fragment) =>
                {
                    ResidentSignalOwnedRoots::Batch(cohort.into_exact_terms())
                }
                owned => owned,
            };
            match owned {
                ResidentSignalOwnedRoots::PortableSmall(small) => {
                    let incoming_message_allocation =
                        Some(dreamvm_term::RegionSetIncomingMessageAllocation::new(
                            if credit
                                .accepted_placement
                                .is_some_and(SelectedMessagePlacement::forces_fragment)
                            {
                                0
                            } else {
                                usize::MAX
                            },
                        ));
                    let fast_install = heap.try_install_portable_small_message_with_fragment_slot(
                        lease,
                        &small,
                        incoming_message_allocation,
                        &mut reserve_fragment_slot,
                        None,
                    );
                    retirement_incident = match fast_install {
                        Ok(Some(built)) => {
                            fragment_words = built.fragment_words();
                            let (span, admissions) =
                                built.publish_into_with_fragment_span(&mut outputs[0]);
                            fragment_span = span;
                            credit.literal_area_admissions = admissions;
                            false
                        }
                        Ok(None) => {
                            let prepared_plan = match small.prepare_plan() {
                                Ok(plan) => plan,
                                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation) => {
                                    return Err(
                                        ResidentInboxPublicationInstallFailure::RetrySignal {
                                            failure:
                                                ResidentInboxPublicationRetry::RootScratchAllocation,
                                            recipe: restore_prevalidated_signal(
                                                credit,
                                                Some(ResidentSignalOwnedRoots::PortableSmall(
                                                    small,
                                                )),
                                                target,
                                            ),
                                        },
                                    );
                                }
                                Err(_) => {
                                    return Err(
                                        ResidentInboxPublicationInstallFailure::SignalPreparation,
                                    );
                                }
                            };
                            let mut roots = Some(Vec::new());
                            let mut plan = Some(prepared_plan);
                            let installer = match heap.prepare_guarded_owned_term_term_build(
                                lease,
                                &mut roots,
                                &mut plan,
                                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                                admit,
                            ) {
                                Ok(installer) => installer,
                                Err(refusal) => {
                                    use ProcessRegionOwnedTermTermBuildPreparationFailure as PreparationFailure;
                                    let failure = match refusal {
                                        PreparationFailure::Inventory(failure) =>
                                            ResidentInboxPublicationRetry::Inventory(failure),
                                        PreparationFailure::RootScratchAllocationFailure =>
                                            ResidentInboxPublicationRetry::RootScratchAllocation,
                                        PreparationFailure::EncodeFenced =>
                                            ResidentInboxPublicationRetry::EncodeFenced,
                                        _ => return Err(ResidentInboxPublicationInstallFailure::SignalPreparation),
                                    };
                                    return Err(
                                        ResidentInboxPublicationInstallFailure::RetrySignal {
                                            failure,
                                            recipe: restore_prevalidated_signal(
                                                credit,
                                                Some(ResidentSignalOwnedRoots::PortableSmall(
                                                    small,
                                                )),
                                                target,
                                            ),
                                        },
                                    );
                                }
                            };
                            let guarded_install = installer
                                .into_installer()
                                .with_incoming_message_allocation(incoming_message_allocation)
                                .install_message_with_fragment_slot_and_ref_events(
                                    &mut reserve_fragment_slot,
                                    None,
                                );
                            let commit = match guarded_install {
                                Ok(commit) => commit,
                                Err(failure) => {
                                    if fragment_slot_refused.get() && !failure.retirement_incident {
                                        let recipe = restore_prevalidated_signal(
                                            credit,
                                            Some(ResidentSignalOwnedRoots::PortableSmall(small)),
                                            target,
                                        );
                                        return Err(
                                            ResidentInboxPublicationInstallFailure::RetrySignal {
                                                failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                                recipe,
                                            },
                                        );
                                    }
                                    return Err(ResidentInboxPublicationInstallFailure::Install(
                                        failure,
                                    ));
                                }
                            };
                            let (built, _objects, _words, retirement_incident) =
                                commit.into_parts();
                            let built = built.into_single_publication().map_err(|_| {
                                ResidentInboxPublicationInstallFailure::SignalPreparation
                            })?;
                            fragment_words = built.fragment_words();
                            let (span, admissions) =
                                built.publish_into_with_fragment_span(&mut outputs[0]);
                            fragment_span = span;
                            credit.literal_area_admissions = admissions;
                            retirement_incident
                        }
                        Err(dreamvm_gc::PortableSmallMessageInstallError::Install(failure)) => {
                            return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                        }
                        Err(refusal) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: match refusal {
                                    dreamvm_gc::PortableSmallMessageInstallError::EncodeFenced =>
                                        ResidentInboxPublicationRetry::EncodeFenced,
                                    dreamvm_gc::PortableSmallMessageInstallError::FragmentSlotRefused =>
                                        ResidentInboxPublicationRetry::RootScratchAllocation,
                                    dreamvm_gc::PortableSmallMessageInstallError::Install(_) => unreachable!(),
                                },
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    Some(ResidentSignalOwnedRoots::PortableSmall(small)),
                                    target,
                                ),
                            });
                        }
                    };
                }
                ResidentSignalOwnedRoots::Cohort(owned) => {
                    let mut owned = Some(owned);
                    let fast = heap.try_install_nonmoving_owned_inbox_cohort(
                        lease,
                        &mut owned,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                    );
                    let commit = match fast {
                        Ok(Ok(Some(commit))) => commit,
                        Ok(Ok(None)) => {
                            let installer = match heap.prepare_guarded_owned_term_cohort_install(
                                lease,
                                &mut owned,
                                |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                                &mut outputs[..root_count],
                                admit,
                            ) {
                                Ok(installer) => installer,
                                Err(
                                    ProcessRegionOwnedTermCohortInstallPreparationFailure::Inventory(
                                        failure,
                                    ),
                                ) => {
                                    return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                                        recipe: restore_prevalidated_signal(
                                            credit,
                                            owned.take().map(ResidentSignalOwnedRoots::Cohort),
                                            target,
                                        ),
                                    });
                                }
                                Err(refusal @ (ProcessRegionOwnedTermCohortInstallPreparationFailure::RootScratchAllocationFailure
                        | ProcessRegionOwnedTermCohortInstallPreparationFailure::EncodeFenced)) => {
                                    return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                        failure: if matches!(refusal, ProcessRegionOwnedTermCohortInstallPreparationFailure::EncodeFenced) {
                                    ResidentInboxPublicationRetry::EncodeFenced
                                } else {
                                    ResidentInboxPublicationRetry::RootScratchAllocation
                                },
                                        recipe: restore_prevalidated_signal(
                                            credit,
                                            owned.take().map(ResidentSignalOwnedRoots::Cohort),
                                            target,
                                        ),
                                    });
                                }
                                Err(
                                    ProcessRegionOwnedTermCohortInstallPreparationFailure::TermDomain(_)
                                    | ProcessRegionOwnedTermCohortInstallPreparationFailure::OwnedTerm(_)
                                    | ProcessRegionOwnedTermCohortInstallPreparationFailure::OutputArity {
                                        ..
                                    },
                                ) => {
                                    return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                                }
                            };
                            installer
                                .install()
                                .map_err(ResidentInboxPublicationInstallFailure::Install)?
                        }
                        Err(_) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                        Ok(Err(failure)) => {
                            return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                        }
                    };
                    retirement_incident = commit.retirement_incident;
                    credit.literal_area_admissions =
                        dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                            commit.literal_area_admissions,
                        );
                }
                ResidentSignalOwnedRoots::Batch(roles) => {
                    let mut roles = Some(roles);
                    let fast = if credit
                        .accepted_placement
                        .is_some_and(SelectedMessagePlacement::forces_fragment)
                    {
                        Ok(Ok(None))
                    } else {
                        heap.try_install_nonmoving_owned_inbox_batch(
                            lease,
                            &mut roles,
                            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                            &mut outputs[..root_count],
                        )
                    };
                    let commit = match fast {
                        Ok(Ok(Some(commit))) => commit,
                        Ok(Ok(None)) => {
                            let installer = match heap.prepare_guarded_owned_term_import_batch_install(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                        admit,
                    ) {
                        Ok(installer) => installer,
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory(
                                failure,
                            ),
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::Inventory(failure),
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    roles.take().map(ResidentSignalOwnedRoots::Batch),
                                    target,
                                ),
                            });
                        }
                        Err(refusal @ (ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced)) => {
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: if matches!(refusal, ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    roles.take().map(ResidentSignalOwnedRoots::Batch),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                                ..
                            },
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                    };
                            let installer = if credit
                                .accepted_placement
                                .is_some_and(SelectedMessagePlacement::forces_fragment)
                            {
                                installer.with_incoming_message_allocation(Some(
                                    dreamvm_term::RegionSetIncomingMessageAllocation::new(0),
                                ))
                            } else {
                                installer
                            };
                            match installer
                                .install_import_batch_with_fragment_slot(&mut reserve_fragment_slot)
                            {
                                Ok(commit) => commit,
                                Err(failure) => {
                                    if fragment_slot_refused.get()
                                        && !failure.retirement_incident
                                        && let Some(roles) = roles.take()
                                    {
                                        return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                                            recipe: restore_prevalidated_signal(credit, Some(ResidentSignalOwnedRoots::Batch(roles)), target),
                                        });
                                    }
                                    return Err(ResidentInboxPublicationInstallFailure::Install(
                                        failure,
                                    ));
                                }
                            }
                        }
                        Err(_) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                        Ok(Err(failure)) => {
                            return Err(ResidentInboxPublicationInstallFailure::Install(failure));
                        }
                    };
                    retirement_incident = commit.retirement_incident;
                    fragment_words = commit.fragment_words;
                    fragment_span = commit.fragment_span;
                    credit.literal_area_admissions =
                        dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                            commit.literal_area_admissions,
                        );
                }
                ResidentSignalOwnedRoots::ExitReasonAndTrace { reason, label } => {
                    let mut roles = Vec::new();
                    if roles.try_reserve_exact(2).is_err() || roles.capacity() != 2 {
                        return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                            failure: ResidentInboxPublicationRetry::RootScratchAllocation,
                            recipe: restore_prevalidated_signal(
                                credit,
                                Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                    reason,
                                    label,
                                }),
                                target,
                            ),
                        });
                    }
                    roles.push(reason);
                    roles.push(label);
                    let mut roles = Some(roles);
                    let installer = match heap.prepare_guarded_owned_term_import_batch_install(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                        admit,
                    ) {
                        Ok(installer) => installer,
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::Inventory(
                                failure,
                            ),
                        ) => {
                            let mut roles = roles
                                .take()
                                .expect("inventory rejection preserves replacement roles")
                                .into_iter();
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: ResidentInboxPublicationRetry::Inventory(failure),
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                        reason: roles.next().expect("reason role is retained"),
                                        label: roles.next().expect("label role is retained"),
                                    }),
                                    target,
                                ),
                            });
                        }
                        Err(refusal @ (ProcessRegionOwnedTermImportBatchInstallPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced)) => {
                            let mut roles = roles
                                .take()
                                .expect("scratch rejection preserves replacement roles")
                                .into_iter();
                            return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                                failure: if matches!(refusal, ProcessRegionOwnedTermImportBatchInstallPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                                recipe: restore_prevalidated_signal(
                                    credit,
                                    Some(ResidentSignalOwnedRoots::ExitReasonAndTrace {
                                        reason: roles.next().expect("reason role is retained"),
                                        label: roles.next().expect("label role is retained"),
                                    }),
                                    target,
                                ),
                            });
                        }
                        Err(
                            ProcessRegionOwnedTermImportBatchInstallPreparationFailure::TermDomain(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OwnedTerm(_)
                            | ProcessRegionOwnedTermImportBatchInstallPreparationFailure::OutputArity {
                                ..
                            },
                        ) => {
                            return Err(ResidentInboxPublicationInstallFailure::SignalPreparation);
                        }
                    };
                    let commit = installer
                        .install_import_batch()
                        .map_err(ResidentInboxPublicationInstallFailure::Install)?;
                    retirement_incident = commit.retirement_incident;
                    credit.literal_area_admissions =
                        dreamvm_gc::ProcessLiteralAreaAdmissionCustody::from_owned(
                            commit.literal_area_admissions,
                        );
                }
            }
        } else {
            let _ = admit;
            heap.validate_guarded_resident_inbox_domain(lease)
                .map_err(|_| ResidentInboxPublicationInstallFailure::SignalPreparation)?;
        }
        let mut signal = target.install(outputs);
        if let Some(mode) = credit.accepted_placement {
            let Signal::AliasMsg { message_data, .. } = signal.as_mut() else {
                unreachable!("selected signal placement belongs to an alias message");
            };
            message_data.data_mode = mode.mode();
            message_data.fragment_words = u32::try_from(fragment_words).unwrap_or(u32::MAX);
            message_data.fragment_span = fragment_span;
        }
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

/// Failure to make one resident mailbox publication allocation-complete.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInboxPublicationPreparationError {
    /// Another candidate owns the inbox or its epoch space is exhausted.
    Reservation {
        /// Exact reservation rejection.
        rejection: ResidentInboxPublicationReservationRejection,
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
    /// The deque rejected capacity for the exact one-entry insertion.
    Allocation {
        /// Exact allocator rejection.
        error: std::collections::TryReserveError,
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
    /// The packed message or root counter would exceed its supported bound.
    CounterOverflow {
        /// Unconsumed staged owner, available for retry or retirement.
        message: ResidentStagedMessage,
    },
    /// The copied arrival no longer names this inbox's installed root slot.
    StaleSameOwner {
        /// Original rootless arrival locator, available for contained retirement.
        message: ResidentStagedMessage,
    },
}

impl ResidentInboxPublicationPreparationError {
    /// Recover the exact unconsumed staged owner.
    #[doc(hidden)]
    pub fn into_message(self) -> ResidentStagedMessage {
        match self {
            Self::Reservation { message, .. }
            | Self::Allocation { message, .. }
            | Self::CounterOverflow { message }
            | Self::StaleSameOwner { message } => message,
        }
    }
}

/// Layout-neutral message and GC-root accounting for one inbox.
///
/// The supported runtime uses 64-bit words. The low field retains the former
/// hot message counter, while the high field adds the exact mutable-root count
/// without adding another word to every process. A mailbox cannot approach the
/// message bound before its entries exhaust the supported process heap.
#[derive(Default)]
pub(super) struct InboxMessageCounts(pub(super) u64);

impl Inbox {
    /// Reserve one cold-state builder placeholder before its source is moved.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque capacity refusal to its selected deferred-message terminal"
    )]
    pub fn try_reserve_deferred_message_signal(&mut self) -> Result<(), ()> {
        self.signal_count.checked_add(1).ok_or(())?;
        self.entries.try_reserve(1).map_err(|_| ())
    }

    pub(crate) fn monitor_flush_mailbox_await_receive(
        &self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<DeferredMonitorReceive, ResidentReceiveCandidateRejection> {
        self.validate_resident_mailbox_await_candidate(candidate)?;
        Ok(DeferredMonitorReceive::MailboxAwait(
            ResidentMailboxAwaitCandidate {
                lane: candidate.lane,
                index: candidate.index,
                generation: candidate.generation,
            },
        ))
    }

    /// Inspect original converted-message identities without projecting terms.
    pub(crate) fn has_deferred_message_matching(
        &self,
        mut matches: impl FnMut(u64) -> bool,
    ) -> bool {
        self.entries.iter().any(|entry| {
            matches!(entry, InboxEntry::Signal(signal)
                if matches!(signal.as_ref(), Signal::DeferredMessage { id, publication: Some(_) }
                    if matches(*id)))
        })
    }

    /// Reserve cancellation of original converted messages without reading
    /// payloads. Classification receives their existing builder IDs only.
    pub(crate) fn prepare_deferred_monitor_flush(
        &mut self,
        mut remove: impl FnMut(u64) -> bool,
        receive: Option<DeferredMonitorReceive>,
    ) -> Result<Option<PreparedDeferredMonitorFlush>, ()> {
        if let Some(candidate) = receive.as_ref() {
            candidate.ordinary_index(self).map_err(|_| ())?;
        }
        let mut indices = Vec::new();
        for (index, entry) in self.entries.iter().enumerate() {
            let InboxEntry::Signal(signal) = entry else {
                continue;
            };
            let Signal::DeferredMessage {
                id,
                publication: Some(_),
            } = signal.as_ref()
            else {
                continue;
            };
            if remove(*id) {
                #[cfg(test)]
                if REFUSE_DEFERRED_MONITOR_FLUSH_MATCH.with(|selected| {
                    if selected.get() == Some(indices.len() + 1) {
                        selected.set(None);
                        true
                    } else {
                        false
                    }
                }) {
                    // Exercise the actual typed capacity refusal after earlier
                    // matching sources have been inspected but not withdrawn.
                    indices.try_reserve_exact(usize::MAX).map_err(|_| ())?;
                }
                indices.try_reserve(1).map_err(|_| ())?;
                indices.push(index);
            }
        }
        if indices.is_empty() && receive.is_none() {
            return Ok(None);
        }
        let removals = indices
            .len()
            .checked_add(usize::from(receive.is_some()))
            .ok_or(())?;
        self.removals
            .checked_add(u64::try_from(removals).map_err(|_| ())?)
            .ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        let snapshot = self.publication_snapshot();
        Ok(Some(PreparedDeferredMonitorFlush {
            reservation: reservation.seal(snapshot),
            snapshot,
            indices,
            receive,
        }))
    }

    /// Move each original placeholder to its already reserved retirement
    /// carrier. No source or token is dropped inside this terminal.
    pub(crate) fn commit_deferred_monitor_flush(
        &mut self,
        prepared: PreparedDeferredMonitorFlush,
        mut retire: impl FnMut(u64, Box<Signal>),
    ) -> Option<ResidentInboxMsgToken> {
        prepared
            .reservation
            .validate(self, prepared.snapshot, Some(prepared.snapshot))
            .expect("a monitor flush retains its exact original inbox");
        let ordinary_receive = prepared.receive.as_ref().and_then(|candidate| {
            candidate
                .ordinary_index(self)
                .expect("the fused receive retains its original coordinate")
        });
        assert!(
            ordinary_receive.is_none_or(|index| !prepared.indices.contains(&index)),
            "the selected message cannot also be a deferred signal placeholder"
        );
        // Both proofs name the original snapshot. Consume the original receive
        // first, then adjust only ordinary coordinates of the same rewrite.
        // No re-selection, refreshed proof, or fallible admission follows it.
        let token = prepared.receive.map(|candidate| candidate.commit(self));
        let removed_deferred = !prepared.indices.is_empty();
        for index in prepared.indices.into_iter().rev() {
            let index = if ordinary_receive.is_some_and(|removed| removed < index) {
                index - 1
            } else {
                index
            };
            let InboxEntry::Signal(signal) = self.remove_entry(index) else {
                unreachable!("the reserved deferred slot remains a signal");
            };
            let Signal::DeferredMessage {
                id,
                publication: Some(_),
            } = signal.as_ref()
            else {
                unreachable!("the reserved converted message keeps its original purpose");
            };
            self.signal_count = self
                .signal_count
                .checked_sub(1)
                .expect("the original deferred marker owns one signal credit");
            retire(*id, signal);
        }
        if removed_deferred {
            self.priority_save_ptr = 0;
            self.save_ptr = 0;
        }
        prepared.reservation.finish();
        self.debug_assert_signal_floor();
        token
    }

    pub(crate) fn prepare_deferred_owned_arrival(
        &mut self,
        id: u64,
        priority: bool,
        data_mode: InboxMessageDataMode,
    ) -> Result<DeferredArrivalPublication, ()> {
        let count = self.signal_count.checked_add(1).ok_or(())?;
        let counts = self.message_counts.checked_add(1, 0).ok_or(())?;
        let deficit = self.deferred_message_count.checked_add(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        self.entries.try_reserve(1).map_err(|_| ())?;
        let marker = Box::new(Signal::DeferredMessage {
            id,
            publication: None,
        });
        let snapshot = self.publication_snapshot();
        let mut final_state = snapshot.after_signal(count).ok_or(())?;
        final_state.message_counts = counts.0;
        final_state.deferred_message_count = deficit;
        Ok(DeferredArrivalPublication {
            reservation: reservation.seal(snapshot),
            final_state,
            marker,
            priority,
            data_mode,
        })
    }

    pub(crate) fn publish_deferred_owned_arrival(
        &mut self,
        mut publication: DeferredArrivalPublication,
        mut purpose: ResidentStagedSeqTrace,
    ) {
        publication
            .reservation
            .validate(self, publication.final_state, Some(publication.final_state))
            .expect("the owned arrival retains its original destination reservation");
        if let (Some(service), ResidentStagedSeqTrace::Live(metadata)) =
            (&self.seq_trace_generation, &mut purpose)
        {
            metadata.admit_destination(service);
        }
        let Signal::DeferredMessage {
            publication: metadata,
            ..
        } = publication.marker.as_mut()
        else {
            unreachable!()
        };
        *metadata = Some(DeferredSignalMessage {
            priority: publication.priority,
            message_data: crate::signal_queue::ResidentSignalMessageData::empty(
                publication.data_mode,
            ),
            token: DeferredSignalToken::Owned {
                purpose,
                monitor_down: None,
            },
            epoch: publication.reservation.epoch,
        });
        self.entries
            .push_back(InboxEntry::Signal(publication.marker));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(self.entries.len() - 1));
        self.message_counts.0 = publication.final_state.message_counts;
        self.deferred_message_count = publication.final_state.deferred_message_count;
        self.signal_count = publication.final_state.signal_count;
        publication.reservation.finish();
    }

    pub(crate) fn admit_deferred_signal_trace(&self, recipe: &mut ResidentSignalPublicationRecipe) {
        if let Some(service) = &self.seq_trace_generation {
            recipe.admit_trace_destination(service);
        }
    }

    pub(crate) fn prepare_arrival_signal_fold_marker(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> Result<Box<Signal>, ()> {
        self.try_reserve_deferred_message_signal()?;
        Ok(Box::new(Signal::ResidentSignalFold { generation }))
    }

    pub(crate) fn publish_arrival_signal_fold_marker(&mut self, marker: Box<Signal>) {
        assert!(matches!(marker.as_ref(), Signal::ResidentSignalFold { .. }));
        self.entries.push_back(InboxEntry::Signal(marker));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(self.entries.len() - 1));
        self.signal_count = self
            .signal_count
            .checked_add(1)
            .expect("the arrival marker reserved its original signal credit");
    }

    /// Read the next deferred-message placeholder without removing it.
    #[doc(hidden)]
    pub fn next_deferred_message_signal(&self) -> Option<(usize, u64)> {
        if self.has_high_priority_signal() || self.signal_count == 0 {
            return None;
        }
        self.debug_assert_signal_floor();
        let start = self.any_signal_floor.get().min(self.entries.len());
        let Some(index) = (start..self.entries.len()).find(|&index| {
            #[cfg(test)]
            DEFERRED_SCAN_STEPS.with(|steps| steps.set(steps.get() + 1));
            matches!(self.entries[index], InboxEntry::Signal(_))
        }) else {
            self.any_signal_floor.set(self.entries.len());
            return None;
        };
        self.any_signal_floor.set(index);
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("the selected deferred scan found a signal")
        };
        let Signal::DeferredMessage { id, .. } = signal.as_ref() else {
            return None;
        };
        Some((index, *id))
    }

    /// Read only a deferred placeholder already admitted by the current fetch.
    #[doc(hidden)]
    pub fn next_private_deferred_message_signal(&self) -> Option<(usize, u64)> {
        self.next_deferred_message_signal()
            .filter(|(index, _)| *index < self.receive_private_end)
    }

    /// Materialize only a builder already present in the logical inner queue.
    #[doc(hidden)]
    pub fn next_inner_deferred_message_signal(&self) -> Option<(usize, u64)> {
        self.next_deferred_message_signal()
            .filter(|(index, _)| *index < self.receive_inner_end)
    }

    /// Reserve the final one- or two-message replacement while the exact
    /// placeholder remains installed.
    #[doc(hidden)]
    #[allow(
        clippy::result_unit_err,
        reason = "the caller maps opaque capacity refusal to its selected deferred-message terminal"
    )]
    pub fn reserve_deferred_message_publication(
        &mut self,
        index: usize,
        id: u64,
        message_count: usize,
    ) -> Result<DeferredMessagePublicationReservation, ()> {
        if !(1..=2).contains(&message_count)
            || self.next_deferred_message_signal() != Some((index, id))
        {
            return Err(());
        }
        let publication = match &self.entries[index] {
            InboxEntry::Signal(signal) => match signal.as_ref() {
                Signal::DeferredMessage { publication, .. } => publication.as_ref(),
                _ => unreachable!(),
            },
            _ => unreachable!(),
        };
        if publication.is_some() && message_count != 1 {
            return Err(());
        }
        let converted = publication.is_some();
        let priority = publication.is_some_and(|message| message.priority);
        let data_mode = publication.map_or(InboxMessageDataMode::OnHeap, |message| {
            message.message_data.data_mode
        });
        let message_fragment_words =
            publication.map_or(0, |message| message.message_data.fragment_words);
        let queued_on_heap_fragment_words = if converted
            && data_mode == InboxMessageDataMode::OnHeap
            && message_fragment_words != 0
        {
            let state = self
                .fragment_state
                .as_ref()
                .expect("an attached message retains its fragment accounting owner");
            Some(
                state
                    .queued_on_heap_fragment_words
                    .checked_add(message_fragment_words)
                    .ok_or(())?,
            )
        } else {
            None
        };
        let root_count =
            publication.map_or(message_count, |message| message.token.final_root_count());
        let after_counts = self
            .message_counts
            .checked_add(if converted { 0 } else { message_count }, root_count)
            .ok_or(())?;
        let signal_count = self.signal_count.checked_sub(1).ok_or(())?;
        let removals = self.removals.checked_add(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        if priority {
            self.priority_messages.try_reserve(1).map_err(|_| ())?;
        }
        if self.entries.try_reserve(message_count - 1).is_err() {
            return Err(());
        }
        let snapshot = self.publication_snapshot();
        let final_state = InboxPublicationSnapshot {
            entries_len: if priority {
                snapshot.entries_len.checked_sub(1).ok_or(())?
            } else {
                snapshot
                    .entries_len
                    .checked_add(message_count - 1)
                    .ok_or(())?
            },
            entries_capacity: snapshot.entries_capacity,
            priority_messages_len: snapshot.priority_messages_len + usize::from(priority),
            priority_messages_capacity: snapshot.priority_messages_capacity,
            save_ptr: if priority && index < snapshot.save_ptr {
                snapshot.save_ptr - 1
            } else if index < snapshot.save_ptr {
                index
            } else {
                snapshot.save_ptr
            },
            priority_save_ptr: if priority {
                0
            } else {
                snapshot.priority_save_ptr
            },
            receive_private_end: if index < snapshot.receive_private_end {
                if priority {
                    snapshot.receive_private_end - 1
                } else {
                    snapshot
                        .receive_private_end
                        .checked_add(message_count - 1)
                        .ok_or(())?
                }
            } else {
                snapshot.receive_private_end
            },
            priority_receive_private_end: snapshot.priority_receive_private_end
                + usize::from(priority && index < snapshot.receive_private_end),
            receive_inner_end: if index < snapshot.receive_inner_end {
                if priority {
                    snapshot.receive_inner_end - 1
                } else {
                    snapshot
                        .receive_inner_end
                        .checked_add(message_count - 1)
                        .ok_or(())?
                }
            } else {
                snapshot.receive_inner_end
            },
            priority_receive_inner_end: snapshot.priority_receive_inner_end
                + usize::from(priority && index < snapshot.receive_inner_end),
            message_counts: after_counts.0,
            deferred_message_count: snapshot
                .deferred_message_count
                .checked_sub(usize::from(converted))
                .ok_or(())?,
            signal_count,
            signal_floor: if priority {
                snapshot
                    .signal_floor
                    .saturating_sub(usize::from(index < snapshot.signal_floor))
            } else {
                if index < snapshot.signal_floor {
                    snapshot
                        .signal_floor
                        .checked_add(message_count - 1)
                        .ok_or(())?
                } else {
                    index.checked_add(message_count).ok_or(())?
                }
            },
            removals,
        };
        Ok(DeferredMessagePublicationReservation {
            reservation: reservation.seal(snapshot),
            final_state,
            index,
            id,
            message_count,
            priority,
            data_mode,
            queued_on_heap_fragment_words,
            priority_marker_scan: priority.then(|| self.prepare_priority_message_marker_scan()),
        })
    }

    /// Cancel one unchanged deferred-message completion reservation.
    #[doc(hidden)]
    pub fn cancel_deferred_message_publication(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.reservation.validate(
            self,
            reservation.final_state,
            reservation
                .reservation
                .rollback
                .map(|_| reservation.final_state),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Replace the retained placeholder with already-built resident messages.
    #[doc(hidden)]
    pub fn publish_deferred_messages(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        messages: &[ExecutionWord],
    ) -> (Option<SelectedInboxMessageBookmark>, u64) {
        self.publish_deferred_message_outputs(reservation, messages, None, 0, None)
    }

    #[doc(hidden)]
    pub fn publish_deferred_signal_message(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        message: ExecutionWord,
        label: Option<ExecutionWord>,
    ) -> (Option<SelectedInboxMessageBookmark>, u64) {
        self.publish_deferred_message_outputs(reservation, &[message], label, 0, None)
    }

    /// Publish a selected deferred send with the Fragment built for its original arrival.
    #[doc(hidden)]
    pub fn publish_deferred_signal_message_with_fragment_span(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        message: ExecutionWord,
        label: Option<ExecutionWord>,
        fragment_words: u32,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    ) -> (Option<SelectedInboxMessageBookmark>, u64) {
        self.publish_deferred_message_outputs(
            reservation,
            &[message],
            label,
            fragment_words,
            fragment_span,
        )
    }

    fn publish_deferred_message_outputs(
        &mut self,
        mut reservation: DeferredMessagePublicationReservation,
        messages: &[ExecutionWord],
        label: Option<ExecutionWord>,
        fragment_words: u32,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    ) -> (Option<SelectedInboxMessageBookmark>, u64) {
        assert_eq!(messages.len(), reservation.message_count);
        reservation
            .reservation
            .validate(
                self,
                reservation.final_state,
                reservation
                    .reservation
                    .rollback
                    .map(|_| reservation.final_state),
            )
            .expect("the deferred-message terminal retains its exclusive inbox reservation");
        let Some(InboxEntry::Signal(signal)) = self.entries.get(reservation.index) else {
            unreachable!("the deferred-message placeholder remains installed")
        };
        assert!(
            matches!(signal.as_ref(), Signal::DeferredMessage { id, .. } if *id == reservation.id),
            "the deferred-message terminal retains its exact placeholder"
        );
        let InboxEntry::Signal(signal) = &mut self.entries[reservation.index] else {
            unreachable!()
        };
        let Signal::DeferredMessage { publication, .. } = signal.as_mut() else {
            unreachable!()
        };
        let publication = publication.take();
        let (token, epoch, mut message_data) = publication.map_or_else(
            || {
                (
                    ResidentInboxMsgToken::Undefined,
                    None,
                    crate::signal_queue::ResidentSignalMessageData::empty(reservation.data_mode),
                )
            },
            |message| {
                (
                    message.token.finish(label),
                    Some(message.epoch),
                    message.message_data,
                )
            },
        );
        let bookmark = epoch.map(|epoch| SelectedInboxMessageBookmark {
            priority: reservation.priority,
            epoch,
        });
        let message_fragment_words = message_data.fragment_words;
        let added_fragment = fragment_span.is_some();
        if added_fragment {
            assert_eq!(message_data.fragment_words, 0);
            assert!(message_data.fragment_span.is_none());
            message_data.fragment_words = fragment_words;
            message_data.fragment_span = fragment_span;
        } else {
            assert_eq!(fragment_words, 0);
        }
        let entry = InboxEntry::Message {
            term: messages[0],
            token,
            publication_epoch: epoch,
            source_signal_epoch: None,
            data_mode: message_data.data_mode,
            fragment_words: message_data.fragment_words,
            fragment_span: message_data.fragment_span,
        };
        if reservation.priority {
            let priority_epoch = Self::priority_message_epoch(&entry);
            let inner = reservation.index < self.receive_inner_end;
            let private = reservation.index < self.receive_private_end;
            self.entries
                .remove(reservation.index)
                .expect("the original placeholder remains");
            self.adjust_any_signal_floor_for_removal(reservation.index);
            self.adjust_receive_for_ordinary_removal(reservation.index);
            // Deferred data can finish after later priority publications. Its
            // original epoch restores that accepted order; no new receive marker
            // can be created while this owner's pending data blocks bytecode.
            let epoch = epoch.expect("a converted priority signal retains its publication");
            let (start, end) = if inner {
                (0, self.priority_receive_inner_end)
            } else if private {
                (
                    self.priority_receive_inner_end,
                    self.priority_receive_private_end,
                )
            } else {
                (
                    self.priority_receive_private_end,
                    self.priority_messages.len(),
                )
            };
            let index = self
                .priority_messages
                .iter()
                .enumerate()
                .take(end)
                .skip(start)
                .find(|(_, entry)| {
                    matches!(entry,
                    InboxEntry::Message { publication_epoch: Some(later), .. } if *later > epoch)
                })
                .map_or(end, |(index, _)| index);
            self.priority_messages.insert(index, entry);
            self.record_priority_message_order(priority_epoch);
            self.adjust_markers_for_priority_insertion(index);
        } else {
            self.entries[reservation.index] = entry;
        }
        for (offset, message) in messages.iter().copied().enumerate().skip(1) {
            self.entries.insert(
                reservation.index + offset,
                InboxEntry::Message {
                    term: message,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: None,
                    source_signal_epoch: None,
                    data_mode: message_data.data_mode,
                    fragment_words: 0,
                    fragment_span: None,
                },
            );
            self.adjust_receive_for_ordinary_insertion(reservation.index + offset);
        }
        let priority_insert_count_units = reservation
            .priority_marker_scan
            .take()
            .map(|scan| self.commit_priority_message_marker_scan(scan))
            .unwrap_or(0);
        assert_eq!(
            reservation.priority,
            priority_insert_count_units != 0,
            "deferred priority publication owns its one marker scan and insertion unit"
        );
        if let Some(queued_on_heap_fragment_words) = reservation.queued_on_heap_fragment_words {
            self.fragment_state
                .as_mut()
                .expect("an attached message retains its fragment accounting owner")
                .queued_on_heap_fragment_words = queued_on_heap_fragment_words;
        }
        if added_fragment {
            self.add_queued_fragment_words(fragment_words, reservation.data_mode, true);
        }
        debug_assert_eq!(
            reservation.queued_on_heap_fragment_words.is_some(),
            reservation.data_mode == InboxMessageDataMode::OnHeap
                && reservation.message_count == 1
                && message_fragment_words != 0,
            "only attached materialized OnHeap deferred messages add mbuf words"
        );
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.receive_private_end = final_state.receive_private_end;
        self.priority_receive_private_end = final_state.priority_receive_private_end;
        self.receive_inner_end = final_state.receive_inner_end;
        self.priority_receive_inner_end = final_state.priority_receive_inner_end;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        (bookmark, priority_insert_count_units)
    }

    /// Reserve the exact message conversion of one resident signal marker.
    #[cfg(test)]
    pub(crate) fn reserve_resident_signal_fold_publication(
        &mut self,
        generation: core::num::NonZeroU64,
        priority: bool,
        root_count: usize,
        monitor_ref: Option<Ref>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        self.reserve_resident_signal_fold_publication_with_data_mode(
            generation,
            priority,
            root_count,
            InboxMessageDataMode::OnHeap,
            monitor_ref,
        )
    }

    pub(crate) fn reserve_resident_signal_fold_publication_with_data_mode(
        &mut self,
        generation: core::num::NonZeroU64,
        priority: bool,
        root_count: usize,
        data_mode: InboxMessageDataMode,
        monitor_ref: Option<Ref>,
    ) -> Result<ResidentSignalFoldPublicationReservation, ()> {
        if !(1..=2).contains(&root_count) {
            return Err(());
        }
        self.debug_assert_signal_floor();
        let mut first_signal = None;
        let index =
            (self.signal_floor..self.entries.len()).find(|&index| match &self.entries[index] {
                InboxEntry::Signal(signal)
                    if matches!(
                        signal.as_ref(),
                        Signal::ResidentSignalFold {
                            generation: installed
                        } if *installed == generation
                    ) =>
                {
                    true
                }
                InboxEntry::Signal(_) => {
                    first_signal.get_or_insert(index);
                    false
                }
                InboxEntry::Message { .. } => false,
            });
        let Some(index) = index else {
            return Err(());
        };
        let monitor_down = match monitor_ref {
            Some(monitor_ref) => {
                Some(ResidentMonitorDownMessageBox::try_new(monitor_ref).map_err(|_| ())?)
            }
            None => None,
        };
        self.deferred_message_count.checked_add(1).ok_or(())?;
        let after_counts = self.message_counts.checked_add(1, root_count).ok_or(())?;
        let signal_count = self.signal_count.checked_sub(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        if priority {
            self.priority_messages.try_reserve(1).map_err(|_| ())?;
        }
        let snapshot = self.publication_snapshot();
        let final_state = InboxPublicationSnapshot {
            entries_len: if priority {
                snapshot.entries_len.checked_sub(1).ok_or(())?
            } else {
                snapshot.entries_len
            },
            entries_capacity: snapshot.entries_capacity,
            priority_messages_len: if priority {
                snapshot.priority_messages_len.checked_add(1).ok_or(())?
            } else {
                snapshot.priority_messages_len
            },
            priority_messages_capacity: snapshot.priority_messages_capacity,
            save_ptr: if priority && index < snapshot.save_ptr {
                snapshot.save_ptr.checked_sub(1).ok_or(())?
            } else if !priority && index < snapshot.save_ptr {
                index
            } else {
                snapshot.save_ptr
            },
            priority_save_ptr: if priority {
                0
            } else {
                snapshot.priority_save_ptr
            },
            receive_private_end: snapshot.receive_private_end
                - usize::from(priority && index < snapshot.receive_private_end),
            priority_receive_private_end: snapshot.priority_receive_private_end
                + usize::from(priority && index < snapshot.receive_private_end),
            receive_inner_end: snapshot.receive_inner_end
                - usize::from(priority && index < snapshot.receive_inner_end),
            priority_receive_inner_end: snapshot.priority_receive_inner_end
                + usize::from(priority && index < snapshot.receive_private_end),
            message_counts: after_counts.0,
            deferred_message_count: snapshot.deferred_message_count,
            signal_count,
            signal_floor: if let Some(first) = first_signal {
                first
            } else if priority {
                index.min(snapshot.entries_len.saturating_sub(1))
            } else {
                index.checked_add(1).ok_or(())?
            },
            // A native cursor may already have passed this signal slot.
            // Both ordinary conversion and priority insertion change what
            // that cursor must reconsider at its next bounded read.
            removals: snapshot.removals.checked_add(1).ok_or(())?,
        };
        Ok(ResidentSignalFoldPublicationReservation {
            reservation: reservation.seal(snapshot),
            final_state,
            index,
            generation,
            monitor_down,
            priority,
            source_signal_epoch: None,
            data_mode,
            priority_marker_scan: priority.then(|| self.prepare_priority_message_marker_scan()),
            root_count,
        })
    }

    /// Release an unchanged selected signal-fold publication reservation.
    pub(crate) fn cancel_resident_signal_fold_publication(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.reservation.validate(
            self,
            reservation.final_state,
            reservation
                .reservation
                .rollback
                .map(|_| reservation.final_state),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Retire the short publication reservation while retaining the original
    /// position, token and epoch in the existing deferred-message carrier.
    pub(crate) fn defer_resident_signal_fold(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
        id: u64,
        token: DeferredSignalToken,
        message_data: Option<crate::signal_queue::ResidentSignalMessageData>,
    ) {
        reservation
            .reservation
            .validate(
                self,
                reservation.final_state,
                reservation
                    .reservation
                    .rollback
                    .map(|_| reservation.final_state),
            )
            .expect("a deferred signal retains its original publication reservation");
        let token = match token {
            DeferredSignalToken::Resident(token) => {
                DeferredSignalToken::Resident(match reservation.monitor_down {
                    Some(down) => ResidentInboxMsgToken::MonitorDown(down.install_token(token)),
                    None => token,
                })
            }
            DeferredSignalToken::Owned {
                purpose,
                monitor_down: None,
            } => DeferredSignalToken::Owned {
                purpose,
                monitor_down: reservation.monitor_down,
            },
            DeferredSignalToken::Owned {
                monitor_down: Some(_),
                ..
            } => unreachable!("the publication owns the original DOWN seat"),
        };
        let Some(InboxEntry::Signal(signal)) = self.entries.get_mut(reservation.index) else {
            unreachable!("the converted signal retains its original slot")
        };
        assert!(
            matches!(signal.as_ref(), Signal::ResidentSignalFold { generation } if *generation == reservation.generation)
        );
        let message_data = message_data.unwrap_or_else(|| {
            crate::signal_queue::ResidentSignalMessageData::empty(reservation.data_mode)
        });
        let fragment_words = message_data.fragment_words;
        let has_fragment_span = message_data.fragment_span.is_some();
        **signal = Signal::DeferredMessage {
            id,
            publication: Some(DeferredSignalMessage {
                priority: reservation.priority,
                message_data,
                token,
                epoch: reservation.reservation.epoch,
            }),
        };
        if has_fragment_span {
            self.add_queued_fragment_span(fragment_words);
        }
        self.message_counts = self
            .message_counts
            .checked_add(1, 0)
            .expect("the reservation already admitted the logical message credit");
        self.deferred_message_count = self
            .deferred_message_count
            .checked_add(1)
            .expect("a deferred payload count is bounded by its admitted message count");
        // The old signal was skippable; the deferred payload is an ordering
        // barrier. Revisit it even before its eventual message is built.
        self.removals = reservation.final_state.removals;
        reservation.reservation.finish();
    }

    /// Replace one exact signal-fold marker with its built resident message.
    pub(crate) fn publish_resident_signal_fold(
        &mut self,
        mut reservation: ResidentSignalFoldPublicationReservation,
        term: ExecutionWord,
        token: ResidentInboxMsgToken,
        message_data: Option<crate::signal_queue::ResidentSignalMessageData>,
    ) -> u64 {
        assert_eq!(
            reservation.root_count,
            message_gc_root_count(&token),
            "one signal-fold reservation retains its exact message root shape"
        );
        reservation
            .reservation
            .validate(
                self,
                reservation.final_state,
                reservation
                    .reservation
                    .rollback
                    .map(|_| reservation.final_state),
            )
            .expect("one signal-fold terminal retains its inbox reservation");
        let message_data = message_data.unwrap_or_else(|| {
            crate::signal_queue::ResidentSignalMessageData::empty(reservation.data_mode)
        });
        let has_fragment_span = message_data.fragment_span.is_some();
        let entry = InboxEntry::Message {
            term,
            token: match reservation.monitor_down {
                Some(monitor_down) => {
                    ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))
                }
                None => token,
            },
            publication_epoch: Some(reservation.reservation.epoch),
            source_signal_epoch: reservation.source_signal_epoch,
            data_mode: message_data.data_mode,
            fragment_words: message_data.fragment_words,
            fragment_span: message_data.fragment_span,
        };
        let Some(InboxEntry::Signal(placeholder)) = self.entries.get(reservation.index) else {
            unreachable!("one signal-fold terminal retains its exact marker")
        };
        assert!(matches!(
            placeholder.as_ref(),
            Signal::ResidentSignalFold {
                generation: installed
            } if *installed == reservation.generation
        ));
        if reservation.priority {
            let priority_epoch = Self::priority_message_epoch(&entry);
            let private = reservation.index < self.receive_private_end;
            let removed = self
                .entries
                .remove(reservation.index)
                .expect("one signal-fold priority terminal retains its marker");
            self.adjust_any_signal_floor_for_removal(reservation.index);
            assert!(matches!(removed, InboxEntry::Signal(_)));
            self.adjust_receive_for_ordinary_removal(reservation.index);
            let index = if private {
                self.priority_receive_inner_end
            } else {
                self.priority_messages.len()
            };
            self.priority_messages.insert(index, entry);
            self.record_priority_message_order(priority_epoch);
            self.adjust_markers_for_priority_insertion(index);
        } else {
            self.entries[reservation.index] = entry;
        }
        let priority_insert_count_units = reservation
            .priority_marker_scan
            .take()
            .map(|scan| self.commit_priority_message_marker_scan(scan))
            .unwrap_or(0);
        assert_eq!(
            reservation.priority,
            priority_insert_count_units != 0,
            "priority publication owns its one marker scan and insertion unit"
        );
        self.add_queued_fragment_words(
            message_data.fragment_words,
            message_data.data_mode,
            has_fragment_span,
        );
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.receive_private_end = final_state.receive_private_end;
        self.priority_receive_private_end = final_state.priority_receive_private_end;
        self.receive_inner_end = final_state.receive_inner_end;
        self.priority_receive_inner_end = final_state.priority_receive_inner_end;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        priority_insert_count_units
    }

    /// Remove one exact signal-fold marker after a non-converting terminal.
    pub(crate) fn discard_resident_signal_fold_placeholder(
        &mut self,
        generation: core::num::NonZeroU64,
    ) -> bool {
        self.debug_assert_signal_floor();
        let mut first_signal = None;
        let index =
            (self.signal_floor..self.entries.len()).find(|&index| match &self.entries[index] {
                InboxEntry::Signal(signal)
                    if matches!(
                        signal.as_ref(),
                        Signal::ResidentSignalFold {
                            generation: installed
                        } if *installed == generation
                    ) =>
                {
                    true
                }
                InboxEntry::Signal(_) => {
                    first_signal.get_or_insert(index);
                    false
                }
                InboxEntry::Message { .. } => false,
            });
        let Some(index) = index else {
            return false;
        };
        let removed = self.remove_entry(index);
        assert!(matches!(removed, InboxEntry::Signal(_)));
        self.signal_count -= 1;
        self.signal_floor = first_signal.unwrap_or(index);
        true
    }

    pub(super) fn publication_snapshot(&self) -> InboxPublicationSnapshot {
        InboxPublicationSnapshot {
            entries_len: self.entries.len(),
            entries_capacity: self.entries.capacity(),
            priority_messages_len: self.priority_messages.len(),
            priority_messages_capacity: self.priority_messages.capacity(),
            save_ptr: self.save_ptr,
            priority_save_ptr: self.priority_save_ptr,
            receive_private_end: self.receive_private_end,
            priority_receive_private_end: self.priority_receive_private_end,
            receive_inner_end: self.receive_inner_end,
            priority_receive_inner_end: self.priority_receive_inner_end,
            message_counts: self.message_counts.0,
            deferred_message_count: self.deferred_message_count,
            signal_count: self.signal_count,
            signal_floor: self.signal_floor,
            removals: self.removals,
        }
    }

    /// Reserve the exact deque slot and packed counter transition for one
    /// unpublished resident message.
    ///
    /// The returned credit owns no inbox borrow. The scheduler may therefore
    /// enumerate the complete process roots and run the destination heap
    /// install before consuming the credit in
    /// [`Self::publish_resident_message`].
    ///
    /// # Errors
    ///
    /// Returns an allocation rejection or a typed packed-counter overflow
    /// before the candidate or any detached source is consumed.
    #[doc(hidden)]
    pub fn reserve_message_insertion(
        &mut self,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        self.reserve_message_insertion_with_mode(
            token,
            priority,
            root_count,
            InboxMessageDataMode::OnHeap,
        )
    }

    #[doc(hidden)]
    pub fn reserve_message_insertion_with_mode(
        &mut self,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
        data_mode: InboxMessageDataMode,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        self.reserve_message_insertion_with_monitor(token, None, priority, root_count, data_mode)
    }

    /// Reserve one reset-token message root directly in its final Inbox lane.
    ///
    /// This is the owner-local send boundary for a stopped peer or a running
    /// self-send. The returned carrier owns the exact queue slot, root credit,
    /// publication epoch, and inline payload seat before the copy or validated
    /// current-owner word is installed.
    #[doc(hidden)]
    pub fn prepare_owner_local_direct_message(
        &mut self,
        placeholder: ExecutionWord,
        priority: bool,
        data_mode: InboxMessageDataMode,
    ) -> Result<PreparedOwnerLocalDirectMessage, InboxMessageInsertionReservationRejection> {
        let reservation = self.reserve_message_insertion_with_mode(
            InboxMessageTokenPurpose::Reset,
            priority,
            1,
            data_mode,
        )?;
        Ok(PreparedOwnerLocalDirectMessage {
            payload: placeholder,
            reservation,
            installed: false,
            fragment_words: 0,
            fragment_span: None,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Reserve the existing alias signal before a stopped-peer graph copy.
    /// The borrowed Inbox keeps its exact publication credit unchanged.
    ///
    /// # Errors
    /// Returns before copy on counter, storage or publication refusal.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub(super) fn reserve_signal_credit(
        &mut self,
    ) -> Result<ResidentSignalPublicationCredit, SignalCreditReservationRejection> {
        let after_signal_count = self
            .signal_count
            .checked_add(1)
            .ok_or(SignalCreditReservationRejection::CounterOverflow)?;
        let reservation = self
            .publication_identity
            .reserve()
            .map_err(SignalCreditReservationRejection::Reservation)?;
        if let Err(error) = self.entries.try_reserve(1) {
            return Err(SignalCreditReservationRejection::Allocation(error));
        }
        let snapshot = self.publication_snapshot();
        let final_state = snapshot
            .after_signal(after_signal_count)
            .ok_or(SignalCreditReservationRejection::CounterOverflow)?;
        Ok(ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_signal_count,
            final_state,
            literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
            accepted_placement: None,
        })
    }

    pub(super) fn reserve_message_credit(
        &mut self,
        priority: bool,
        root_count: usize,
        data_mode: InboxMessageDataMode,
    ) -> Result<ResidentInboxPublicationCredit, MessageCreditReservationRejection> {
        let after = self
            .message_counts
            .checked_add(1, root_count)
            .ok_or(MessageCreditReservationRejection::CounterOverflow)?;
        let reservation = self
            .publication_identity
            .reserve()
            .map_err(MessageCreditReservationRejection::Reservation)?;
        let destination = if priority {
            &mut self.priority_messages
        } else {
            &mut self.entries
        };
        destination
            .try_reserve(1)
            .map_err(MessageCreditReservationRejection::Allocation)?;
        let snapshot = self.publication_snapshot();
        let final_state = snapshot
            .after_message(priority, after.0)
            .ok_or(MessageCreditReservationRejection::CounterOverflow)?;
        Ok(ResidentInboxPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_counts: after.0,
            final_state,
            data_mode,
            accepted_placement: None,
            priority_marker_scan: priority.then(|| self.prepare_priority_message_marker_scan()),
            literal_area_admissions: dreamvm_gc::ProcessLiteralAreaAdmissionCustody::default(),
        })
    }

    /// Reserve the existing alias signal before a stopped-peer graph copy.
    /// The borrowed Inbox keeps its exact publication credit unchanged.
    ///
    /// # Errors
    /// Returns before copy on counter, storage or publication refusal.
    #[doc(hidden)]
    #[allow(clippy::result_unit_err)]
    pub fn prepare_owner_local_alias_signal(
        &mut self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
        data_mode: InboxMessageDataMode,
        pending_fragment_spans: usize,
    ) -> Result<PreparedOwnerLocalAliasSignal<'_>, ()> {
        let credit = self.reserve_signal_credit().map_err(|_| ())?;
        self.validate_resident_signal_credit(&credit)
            .map_err(|_| ())?;
        let target = PreparedSignalTarget::One {
            storage: PreparedSignalTarget::storage(),
            purpose: PreparedOneRootSignal::AliasMessage {
                alias,
                from,
                token: PreparedScalarMessageToken::Reset,
                priority,
            },
        };
        Ok(PreparedOwnerLocalAliasSignal {
            inbox: self,
            credit,
            target,
            data_mode,
            pending_fragment_spans,
            prepared_fragment_words: None,
        })
    }

    /// Reserve one delivered monitor `DOWN` message with its exact reference.
    ///
    /// The private scalar carrier is allocated before publication authority is
    /// consumed. A later demonitor flush can therefore identify and remove the
    /// installed message without opening the resident term heap or allocating.
    ///
    /// # Errors
    ///
    /// Returns before changing the inbox when the cold identity carrier, deque
    /// slot, publication reservation, or packed root counter cannot be
    /// prepared.
    #[doc(hidden)]
    pub fn reserve_monitor_down_message_insertion(
        &mut self,
        monitor_ref: Ref,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        self.reserve_monitor_down_message_insertion_with_mode(
            monitor_ref,
            token,
            priority,
            root_count,
            InboxMessageDataMode::OnHeap,
        )
    }

    #[doc(hidden)]
    pub fn reserve_monitor_down_message_insertion_with_mode(
        &mut self,
        monitor_ref: Ref,
        token: InboxMessageTokenPurpose,
        priority: bool,
        root_count: usize,
        data_mode: InboxMessageDataMode,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        let monitor_down = ResidentMonitorDownMessageBox::try_new(monitor_ref)
            .map_err(InboxMessageInsertionReservationRejection::Allocation)?;
        self.reserve_message_insertion_with_monitor(
            token,
            Some(monitor_down),
            priority,
            root_count,
            data_mode,
        )
    }

    fn reserve_message_insertion_with_monitor(
        &mut self,
        token: InboxMessageTokenPurpose,
        monitor_down: Option<ResidentMonitorDownMessageBox>,
        priority: bool,
        root_count: usize,
        data_mode: InboxMessageDataMode,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        let expected_roots = 1 + usize::from(matches!(token, InboxMessageTokenPurpose::Install(_)));
        if root_count != expected_roots {
            return Err(InboxMessageInsertionReservationRejection::RootArity);
        }
        let credit = self
            .reserve_message_credit(priority, root_count, data_mode)
            .map_err(|rejection| match rejection {
                MessageCreditReservationRejection::Reservation(rejection) => {
                    InboxMessageInsertionReservationRejection::Reservation(rejection)
                }
                MessageCreditReservationRejection::Allocation(error) => {
                    InboxMessageInsertionReservationRejection::Allocation(error)
                }
                MessageCreditReservationRejection::CounterOverflow => {
                    InboxMessageInsertionReservationRejection::CounterOverflow
                }
            })?;
        Ok(InboxMessageInsertionReservation {
            credit,
            token,
            monitor_down,
            priority,
            root_count,
        })
    }

    /// Cancel one still-current scheduler-built mailbox reservation.
    #[doc(hidden)]
    pub fn cancel_message_insertion(
        &mut self,
        reservation: InboxMessageInsertionReservation,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        reservation.credit.reservation.validate(
            self,
            reservation.credit.final_state,
            reservation
                .credit
                .reservation
                .rollback
                .and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(reservation.priority, reservation.credit.after_counts)
                }),
        )?;
        drop(reservation);
        Ok(())
    }

    /// Publish already installed scheduler message roots without allocation.
    #[doc(hidden)]
    #[allow(
        clippy::boxed_local,
        reason = "this preallocated exact source slot transfers into inbox storage without resizing"
    )]
    pub fn publish_reserved_messages(
        &mut self,
        reservation: InboxMessageInsertionReservation,
        roots: Box<[ExecutionWord]>,
    ) -> u64 {
        self.publish_reserved_messages_with_fragment_span(reservation, roots, 0, None)
    }

    /// Publish one reserved message and transfer its attached Fragment source
    /// into the same Inbox carrier as the payload and optional trace label.
    #[doc(hidden)]
    #[allow(
        clippy::boxed_local,
        reason = "the preallocated root cohort transfers into its exact Inbox entry"
    )]
    pub fn publish_reserved_messages_with_fragment_span(
        &mut self,
        reservation: InboxMessageInsertionReservation,
        roots: Box<[ExecutionWord]>,
        fragment_words: u32,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    ) -> u64 {
        let InboxMessageInsertionReservation {
            credit,
            token: token_purpose,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        assert_eq!(roots.len(), root_count);
        let term = roots[0];
        let token = match token_purpose {
            InboxMessageTokenPurpose::Preserve => ResidentInboxMsgToken::Undefined,
            InboxMessageTokenPurpose::Reset => ResidentInboxMsgToken::Nil,
            InboxMessageTokenPurpose::Install(metadata) => {
                ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                    label: roots[1],
                    metadata,
                })
            }
        };
        let token = match monitor_down {
            Some(monitor_down) => {
                ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))
            }
            None => token,
        };
        assert!(
            fragment_words == 0 || fragment_span.is_some(),
            "fragment words retain their exact attached Fragment span"
        );
        self.publish_reserved_message_entry(
            credit,
            priority,
            term,
            token,
            fragment_words,
            fragment_span,
        )
    }

    /// Publish one inline owner-local root into its exact preadmitted lane.
    #[doc(hidden)]
    pub fn publish_owner_local_direct_message(
        &mut self,
        prepared: PreparedOwnerLocalDirectMessage,
    ) -> (SelectedInboxMessageBookmark, u64) {
        let PreparedOwnerLocalDirectMessage {
            reservation,
            payload,
            installed,
            fragment_words,
            fragment_span,
            _thread_bound: _,
        } = prepared;
        assert!(
            installed,
            "a direct Inbox message retains its installed root"
        );
        let bookmark = reservation.selected_message_bookmark();
        let InboxMessageInsertionReservation {
            credit,
            token,
            monitor_down,
            priority,
            root_count,
        } = reservation;
        assert_eq!(root_count, 1);
        assert!(matches!(token, InboxMessageTokenPurpose::Reset));
        assert!(monitor_down.is_none());
        let priority_insert_count_units = self.publish_reserved_message_entry(
            credit,
            priority,
            payload,
            ResidentInboxMsgToken::Nil,
            fragment_words,
            fragment_span,
        );
        (bookmark, priority_insert_count_units)
    }

    fn publish_reserved_message_entry(
        &mut self,
        mut credit: ResidentInboxPublicationCredit,
        priority: bool,
        term: ExecutionWord,
        mut token: ResidentInboxMsgToken,
        fragment_words: u32,
        fragment_span: Option<dreamvm_term::RegionSetLiteralAreaFragmentSpan>,
    ) -> u64 {
        credit
            .reservation
            .validate(
                self,
                credit.final_state,
                credit.reservation.rollback.and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(priority, credit.after_counts)
                }),
            )
            .expect("an exclusive destination retains its mailbox reservation");
        if let Some(service) = &self.seq_trace_generation {
            token.admit_seq_trace_destination(service);
        }
        let has_fragment_span = fragment_span.is_some();
        let entry = InboxEntry::Message {
            term,
            token,
            publication_epoch: Some(credit.reservation.epoch),
            source_signal_epoch: None,
            data_mode: credit.data_mode,
            fragment_words,
            fragment_span,
        };
        if priority {
            let priority_epoch = Self::priority_message_epoch(&entry);
            self.priority_messages.push_back(entry);
            self.record_priority_message_order(priority_epoch);
        } else {
            self.entries.push_back(entry);
        }
        let priority_insert_count_units = credit
            .priority_marker_scan
            .take()
            .map(|scan| self.commit_priority_message_marker_scan(scan))
            .unwrap_or(0);
        assert_eq!(
            priority,
            priority_insert_count_units != 0,
            "priority publication owns its one marker scan and insertion unit"
        );
        self.add_queued_fragment_words(fragment_words, credit.data_mode, has_fragment_span);
        let final_state = credit.final_state;
        credit.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.receive_private_end = final_state.receive_private_end;
        self.priority_receive_private_end = final_state.priority_receive_private_end;
        self.receive_inner_end = final_state.receive_inner_end;
        self.priority_receive_inner_end = final_state.priority_receive_inner_end;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        priority_insert_count_units
    }

    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(crate) fn prepare_resident_message_publication(
        &mut self,
        placeholder: ExecutionWord,
        message: ResidentStagedMessage,
        data_mode: InboxMessageDataMode,
    ) -> Result<PreparedResidentInboxPublication, ResidentInboxPublicationPreparationError> {
        let placeholder = if let ResidentStagedMessageSource::SameOwner(arrival) = &message.source {
            let Some(payload) = self.same_owner_arrival_payload(arrival) else {
                return Err(ResidentInboxPublicationPreparationError::StaleSameOwner { message });
            };
            payload
        } else {
            placeholder
        };
        let roots = message.root_count();
        let data_mode = message
            .accepted_placement
            .map_or(data_mode, SelectedMessagePlacement::mode);
        let mut credit = match self.reserve_message_credit(message.priority, roots, data_mode) {
            Ok(credit) => credit,
            Err(MessageCreditReservationRejection::Reservation(rejection)) => {
                return Err(ResidentInboxPublicationPreparationError::Reservation {
                    rejection,
                    message,
                });
            }
            Err(MessageCreditReservationRejection::Allocation(error)) => {
                return Err(ResidentInboxPublicationPreparationError::Allocation {
                    error,
                    message,
                });
            }
            Err(MessageCreditReservationRejection::CounterOverflow) => {
                return Err(ResidentInboxPublicationPreparationError::CounterOverflow { message });
            }
        };
        let ResidentStagedMessage {
            source,
            token,
            priority,
            from,
            accepted_placement,
        } = message;
        credit.accepted_placement = accepted_placement;
        let token = match token {
            ResidentStagedSeqTrace::Preserve => ResidentInboxMsgToken::Undefined,
            ResidentStagedSeqTrace::Reset => ResidentInboxMsgToken::Nil,
            ResidentStagedSeqTrace::Live(metadata) => {
                ResidentInboxMsgToken::Token(ResidentSeqTraceToken {
                    label: placeholder,
                    metadata,
                })
            }
        };
        Ok(PreparedResidentInboxPublication {
            credit,
            source,
            payload: placeholder,
            token,
            priority,
            from,
            _thread_bound: std::marker::PhantomData,
        })
    }

    fn prepare_resident_built_term_publication<Recipe, Parts>(
        &mut self,
        placeholder: ExecutionWord,
        recipe: Recipe,
        data_mode: InboxMessageDataMode,
        into_prepared: impl FnOnce(
            Recipe,
        ) -> Result<
            (Vec<OwnedTerm>, PreparedTermBuildPlan, Parts),
            PreparationFailure<Recipe>,
        >,
    ) -> Result<PrevalidatedResidentBuiltTermPublication<Parts>, PreparationFailure<Recipe>> {
        let output = placeholder;
        let reservation = match self.reserve_message_insertion_with_mode(
            InboxMessageTokenPurpose::Preserve,
            false,
            1,
            data_mode,
        ) {
            Ok(reservation) => reservation,
            Err(
                InboxMessageInsertionReservationRejection::Allocation(_)
                | InboxMessageInsertionReservationRejection::Reservation(
                    ResidentInboxPublicationReservationRejection::Busy,
                ),
            ) => {
                return Err(PreparationFailure::Retry(recipe));
            }
            Err(
                InboxMessageInsertionReservationRejection::RootArity
                | InboxMessageInsertionReservationRejection::CounterOverflow
                | InboxMessageInsertionReservationRejection::Reservation(
                    ResidentInboxPublicationReservationRejection::EpochExhausted,
                ),
            ) => {
                return Err(PreparationFailure::Fatal(recipe));
            }
        };
        let (roots, plan, parts) = match into_prepared(recipe) {
            Ok(parts) => parts,
            Err(failure) => {
                drop(reservation);
                return Err(failure);
            }
        };
        Ok(PrevalidatedResidentBuiltTermPublication {
            reservation,
            roots: Some(roots),
            plan: Some(plan),
            parts,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    fn prepare_resident_system_task_reply_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSystemTaskReplyRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<
        PrevalidatedResidentSystemTaskReplyPublication,
        PreparationFailure<ResidentSystemTaskReplyRecipe>,
    > {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let (request_id, plan, tag, result) = recipe.into_prepared_parts()?;
            Ok((
                request_id,
                plan,
                ResidentSystemTaskReplyParts { tag, result },
            ))
        })
    }

    fn prepare_resident_exit_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentExitTraceRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<PrevalidatedResidentExitTracePublication, PreparationFailure<ResidentExitTraceRecipe>>
    {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let (reason, plan, tracee, timestamp) = recipe.into_prepared_parts()?;
            Ok((reason, plan, ResidentExitTraceParts { tracee, timestamp }))
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_call_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentCallTraceRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<PrevalidatedResidentCallTracePublication, PreparationFailure<ResidentCallTraceRecipe>>
    {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let (roots, plan, tracee, timestamp, shape) = recipe.into_prepared_parts()?;
            Ok((
                roots,
                plan,
                ResidentCallTraceParts {
                    tracee,
                    timestamp,
                    shape,
                },
            ))
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(super) fn prepare_resident_seq_trace_receive_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSeqTraceReceiveRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<
        PrevalidatedResidentSeqTraceReceivePublication,
        PreparationFailure<ResidentSeqTraceReceiveRecipe>,
    > {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let generation = recipe.generation.clone();
            let (roots, plan, last_count, serial, sender, receiver, timestamp) =
                recipe.into_prepared_parts()?;
            Ok((
                roots,
                plan,
                ResidentSeqTraceReceiveParts {
                    generation,
                    last_count,
                    serial,
                    sender,
                    receiver,
                    timestamp,
                },
            ))
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(super) fn prepare_resident_send_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSendTraceRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<PrevalidatedResidentSendTracePublication, PreparationFailure<ResidentSendTraceRecipe>>
    {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let (roots, plan, tracee, target, operation, timestamp) =
                recipe.into_prepared_parts()?;
            Ok((
                roots,
                plan,
                ResidentSendTraceParts {
                    tracee,
                    target,
                    operation,
                    timestamp,
                },
            ))
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_seq_trace_send_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSeqTraceSendRecipe,
        data_mode: InboxMessageDataMode,
    ) -> Result<
        PrevalidatedResidentSeqTraceSendPublication,
        PreparationFailure<ResidentSeqTraceSendRecipe>,
    > {
        self.prepare_resident_built_term_publication(placeholder, recipe, data_mode, |recipe| {
            let generation = recipe.generation.clone();
            let (roots, plan, last_count, serial, sender, receiver, timestamp) =
                recipe.into_prepared_parts()?;
            Ok((
                roots,
                plan,
                ResidentSeqTraceSendParts {
                    generation,
                    last_count,
                    serial,
                    sender,
                    receiver,
                    timestamp,
                },
            ))
        })
    }

    /// Reserve the exact signal-lane slot and counter transition for one
    /// resident signal, including a zero-root scalar signal.
    ///
    /// The returned candidate owns inert role slots and the complete detached
    /// recipe without exposing either. Scheduler integration must prepare its
    /// existing owned-term cohort installer under the complete RootInventory
    /// before this process layer can add an install and publish terminal.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(crate) fn prepare_resident_signal_publication(
        &mut self,
        _placeholder: ExecutionWord,
        recipe: ResidentSignalPublicationRecipe,
    ) -> Result<PreparedResidentSignalPublication, ResidentSignalPublicationPreparationError> {
        let mut credit = match self.reserve_signal_credit() {
            Ok(credit) => credit,
            Err(SignalCreditReservationRejection::Reservation(rejection)) => {
                return Err(ResidentSignalPublicationPreparationError::Reservation {
                    rejection,
                    recipe,
                });
            }
            Err(SignalCreditReservationRejection::Allocation(error)) => {
                return Err(ResidentSignalPublicationPreparationError::Allocation {
                    error,
                    recipe,
                });
            }
            Err(SignalCreditReservationRejection::CounterOverflow) => {
                return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
            }
        };
        credit.accepted_placement = recipe.accepted_placement;
        recipe.retain_scalar_contract();
        let (roots, target) = recipe.into_prepared_signal();
        Ok(PreparedResidentSignalPublication {
            credit,
            roots,
            target,
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    fn prepare_resident_identity_signal_publication_from_signal(
        &mut self,
        signal: Signal,
    ) -> Result<PreparedResidentSignalPublication, ResidentIdentitySignalPublicationPreparationError>
    {
        let credit = match self.reserve_signal_credit() {
            Ok(credit) => credit,
            Err(SignalCreditReservationRejection::Reservation(rejection)) => {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Reservation {
                        rejection,
                        signal,
                    },
                );
            }
            Err(SignalCreditReservationRejection::Allocation(_)) => {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Allocation { signal },
                );
            }
            Err(SignalCreditReservationRejection::CounterOverflow) => {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
                );
            }
        };
        Ok(PreparedResidentSignalPublication {
            credit,
            roots: None,
            target: PreparedSignalTarget::Zero {
                storage: PreparedSignalTarget::storage(),
                signal,
            },
            _thread_bound: std::marker::PhantomData,
        })
    }

    #[allow(
        clippy::result_large_err,
        reason = "preparation rejection retains the exact source recipe for retry or retirement"
    )]
    pub(crate) fn prepare_selected_staged_publication(
        &mut self,
        placeholder: ExecutionWord,
        entry: StagedEntry,
        data_mode: InboxMessageDataMode,
    ) -> Result<PrevalidatedResidentStagedPublication, ResidentStagedPublicationPreparationFailure>
    {
        match entry {
            StagedEntry::ResidentMessage(message) => {
                let prepared = match self.prepare_resident_message_publication(
                    placeholder,
                    message,
                    data_mode,
                ) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentMessage(error.into_message()),
                        ));
                    }
                };
                if self
                    .validate_resident_message_publication(&prepared)
                    .is_err()
                {
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                        StagedEntry::ResidentMessage(restore_prepared_message(prepared)),
                    ));
                }
                Ok(PrevalidatedResidentStagedPublication::Message(
                    self.prevalidate_resident_message_publication(prepared)
                        .expect("the unchanged prepared message remains validated"),
                ))
            }
            StagedEntry::ResidentSystemTaskReply(recipe) => self
                .prepare_resident_system_task_reply_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::SystemTaskReply)
                .map_err(|failure| {
                    failure
                        .map_entry(|recipe| StagedEntry::ResidentSystemTaskReply(Box::new(recipe)))
                }),
            StagedEntry::ResidentCallTrace(recipe) => self
                .prepare_resident_call_trace_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::CallTrace)
                .map_err(|failure| {
                    failure.map_entry(|recipe| StagedEntry::ResidentCallTrace(Box::new(recipe)))
                }),
            StagedEntry::ResidentSendTrace(recipe) => self
                .prepare_resident_send_trace_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::SendTrace)
                .map_err(|failure| {
                    failure.map_entry(|recipe| StagedEntry::ResidentSendTrace(Box::new(recipe)))
                }),
            StagedEntry::ResidentSeqTraceSend(recipe) => self
                .prepare_resident_seq_trace_send_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::SeqTraceSend)
                .map_err(|failure| {
                    failure.map_entry(|recipe| StagedEntry::ResidentSeqTraceSend(Box::new(recipe)))
                }),
            StagedEntry::ResidentExitTrace(recipe) => self
                .prepare_resident_exit_trace_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::ExitTrace)
                .map_err(|failure| {
                    failure.map_entry(|recipe| StagedEntry::ResidentExitTrace(Box::new(recipe)))
                }),
            StagedEntry::ResidentSeqTraceReceive(recipe) => self
                .prepare_resident_seq_trace_receive_publication(placeholder, *recipe, data_mode)
                .map(PrevalidatedResidentStagedPublication::SeqTraceReceive)
                .map_err(|failure| {
                    failure
                        .map_entry(|recipe| StagedEntry::ResidentSeqTraceReceive(Box::new(recipe)))
                }),
            StagedEntry::ResidentSystemTaskRequest { signal, failure } => {
                let ResidentStagedSignal::Recipe(recipe) = signal.into_resident_signal() else {
                    unreachable!("a selected system-task request retains one rooted recipe")
                };
                let prepared = match self.prepare_resident_signal_publication(placeholder, recipe) {
                    Ok(prepared) => prepared,
                    Err(error) => {
                        return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSystemTaskRequest {
                                signal: Box::new(StagedSignal::from_resident_recipe(
                                    error.into_recipe(),
                                )),
                                failure,
                            },
                        ));
                    }
                };
                if self
                    .validate_resident_signal_publication(&prepared)
                    .is_err()
                {
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                        StagedEntry::ResidentSystemTaskRequest {
                            signal: Box::new(StagedSignal::from_resident_recipe(
                                restore_prepared_signal(prepared),
                            )),
                            failure,
                        },
                    ));
                }
                let publication = self
                    .prevalidate_resident_signal_publication(prepared)
                    .expect("the unchanged system-task request remains validated");
                Ok(PrevalidatedResidentStagedPublication::SystemTaskRequest {
                    publication,
                    failure,
                })
            }
            StagedEntry::Signal(signal) => {
                if matches!(&signal.0, StagedSignalKind::MessageQueueDataConversion(_))
                    && self.recv_markers.is_none()
                {
                    match RecvMarkerTableBox::try_new() {
                        Ok(markers) => self.recv_markers = Some(markers),
                        Err(()) => {
                            return Err(ResidentStagedPublicationPreparationFailure::Retry(
                                StagedEntry::Signal(signal),
                            ));
                        }
                    }
                }
                let (prepared, identity) = match signal.into_resident_signal() {
                    ResidentStagedSignal::Recipe(recipe) => {
                        match self.prepare_resident_signal_publication(placeholder, recipe) {
                            Ok(prepared) => (prepared, false),
                            Err(error) => {
                                return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                                    StagedEntry::Signal(Box::new(
                                        StagedSignal::from_resident_recipe(error.into_recipe()),
                                    )),
                                ));
                            }
                        }
                    }
                    ResidentStagedSignal::Identity(signal) => {
                        match self.prepare_resident_identity_signal_publication_from_signal(signal)
                        {
                            Ok(prepared) => (prepared, true),
                            Err(error) => {
                                let (_, signal) = error.into_parts();
                                return Err(ResidentStagedPublicationPreparationFailure::Fatal(
                                    StagedEntry::Signal(Box::new(
                                        StagedSignal::from_identity_signal(signal),
                                    )),
                                ));
                            }
                        }
                    }
                };
                if self
                    .validate_resident_signal_publication(&prepared)
                    .is_err()
                {
                    let entry = if identity {
                        let PreparedResidentSignalPublication {
                            credit,
                            roots,
                            target,
                            _thread_bound: _,
                        } = prepared;
                        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(
                            restore_identity_signal(credit, roots, target),
                        )))
                    } else {
                        StagedEntry::Signal(Box::new(StagedSignal::from_resident_recipe(
                            restore_prepared_signal(prepared),
                        )))
                    };
                    return Err(ResidentStagedPublicationPreparationFailure::Fatal(entry));
                }
                let publication = self
                    .prevalidate_resident_signal_publication(prepared)
                    .expect("the unchanged prepared signal remains validated");
                Ok(if identity {
                    PrevalidatedResidentStagedPublication::Identity(publication)
                } else {
                    PrevalidatedResidentStagedPublication::Signal(publication)
                })
            }
        }
    }

    /// Validate one message credit before any root or source enters transit.
    fn validate_resident_message_publication(
        &self,
        publication: &PreparedResidentInboxPublication,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        publication.credit.reservation.validate(
            self,
            publication.credit.final_state,
            publication
                .credit
                .reservation
                .rollback
                .and_then(|rollback| {
                    rollback
                        .snapshot
                        .after_message(publication.priority, publication.credit.after_counts)
                }),
        )
    }

    /// Validate one message credit before any root or source enters transit.
    #[doc(hidden)]
    pub(crate) fn prevalidate_resident_message_publication(
        &self,
        publication: PreparedResidentInboxPublication,
    ) -> Result<PrevalidatedResidentInboxPublication, ResidentInboxPublicationCreditRejection> {
        self.validate_resident_message_publication(&publication)?;
        let PreparedResidentInboxPublication {
            credit,
            source,
            payload,
            token,
            priority,
            from,
            _thread_bound: _,
        } = publication;
        Ok(PrevalidatedResidentInboxPublication {
            credit,
            source,
            payload,
            token,
            priority,
            from,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Validate one signal credit before any root or source enters transit.
    fn validate_resident_signal_credit(
        &self,
        credit: &ResidentSignalPublicationCredit,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        credit.reservation.validate(
            self,
            credit.final_state,
            credit
                .reservation
                .rollback
                .and_then(|rollback| rollback.snapshot.after_signal(credit.after_signal_count)),
        )
    }

    /// Validate one signal credit before any root or source enters transit.
    fn validate_resident_signal_publication(
        &self,
        publication: &PreparedResidentSignalPublication,
    ) -> Result<(), ResidentInboxPublicationCreditRejection> {
        self.validate_resident_signal_credit(&publication.credit)
    }

    /// Validate one signal credit before any root or source enters transit.
    #[doc(hidden)]
    pub(crate) fn prevalidate_resident_signal_publication(
        &self,
        publication: PreparedResidentSignalPublication,
    ) -> Result<PrevalidatedResidentSignalPublication, ResidentInboxPublicationCreditRejection>
    {
        self.validate_resident_signal_publication(&publication)?;
        let PreparedResidentSignalPublication {
            credit,
            roots,
            target,
            _thread_bound: _,
        } = publication;
        Ok(PrevalidatedResidentSignalPublication {
            credit,
            roots,
            target,
            _thread_bound: std::marker::PhantomData,
        })
    }

    /// Bind one installed carrier to the exact inbox that owns its reservation.
    #[doc(hidden)]
    pub(crate) fn prepare_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> PreparedSchedulerResidentInboxPostcommitPublication<'_> {
        PreparedSchedulerResidentInboxPostcommitPublication {
            inbox: self,
            publication,
        }
    }

    /// Consume the owner-qualified postcommit token into exact queue state.
    fn publish_scheduler_resident_inbox_postcommit(
        &mut self,
        publication: SchedulerResidentInboxPostcommitPublication,
    ) -> (bool, u64, dreamvm_gc::ProcessLiteralAreaAdmissionCustody) {
        let SchedulerResidentInboxPostcommitPublication {
            kind,
            retirement_incident,
            _thread_bound: _,
        } = publication;
        let priority_insert_count_units;
        let literal_area_admissions;
        let final_state = match kind {
            SchedulerResidentInboxPostcommitKind::Message {
                mut credit,
                mut entry,
                priority,
                from: _,
                event_generation,
                same_owner_arrival,
            } => {
                if let Some(arrival) = same_owner_arrival {
                    if let InboxEntry::Message {
                        data_mode,
                        fragment_words,
                        fragment_span,
                        ..
                    } = &mut entry
                    {
                        let (source_mode, source_words, source_span) =
                            self.take_same_owner_arrival_fragment_state(&arrival);
                        *data_mode = source_mode;
                        *fragment_words = source_words;
                        *fragment_span = source_span;
                    }
                    self.retire_same_owner_arrival(arrival);
                }
                if event_generation
                    .as_ref()
                    .is_some_and(|stamp| !stamp.is_current())
                {
                    // This event never enters the queue. Release its sole
                    // publication seat without applying the insertion counts.
                    credit.reservation.finish();
                    drop(entry);
                    literal_area_admissions = std::mem::take(&mut credit.literal_area_admissions);
                    return (retirement_incident, 0, literal_area_admissions);
                }
                if let (Some(service), InboxEntry::Message { token, .. }) =
                    (&self.seq_trace_generation, &mut entry)
                {
                    token.admit_seq_trace_destination(service);
                }
                let (fragment_words, data_mode, has_fragment_span) = match &entry {
                    InboxEntry::Message {
                        fragment_words,
                        data_mode,
                        fragment_span,
                        ..
                    } => (*fragment_words, *data_mode, fragment_span.is_some()),
                    _ => (0, InboxMessageDataMode::OnHeap, false),
                };
                if priority {
                    let priority_epoch = Self::priority_message_epoch(&entry);
                    self.priority_messages.push_back(entry);
                    self.record_priority_message_order(priority_epoch);
                } else {
                    self.entries.push_back(entry);
                }
                priority_insert_count_units = credit
                    .priority_marker_scan
                    .map(|scan| self.commit_priority_message_marker_scan(scan))
                    .unwrap_or(0);
                self.add_queued_fragment_words(fragment_words, data_mode, has_fragment_span);
                let final_state = credit.final_state;
                credit.reservation.finish();
                literal_area_admissions = std::mem::take(&mut credit.literal_area_admissions);
                final_state
            }
            SchedulerResidentInboxPostcommitKind::Signal { credit, signal } => {
                return self.publish_scheduler_signal_postcommit(
                    credit,
                    signal,
                    retirement_incident,
                );
            }
        };
        self.publish_inbox_terminal_snapshot(final_state);
        (
            retirement_incident,
            priority_insert_count_units,
            literal_area_admissions,
        )
    }

    fn publish_scheduler_signal_postcommit(
        &mut self,
        mut credit: ResidentSignalPublicationCredit,
        mut signal: Box<Signal>,
        retirement_incident: bool,
    ) -> (bool, u64, dreamvm_gc::ProcessLiteralAreaAdmissionCustody) {
        if let Signal::AliasMsg {
            publication_epoch, ..
        } = signal.as_mut()
        {
            *publication_epoch = Some(credit.reservation.epoch);
        }
        // The original marker binding supplies its typed identity.
        // A cancelled binding stays inert without postcommit validation.
        let implicit_marker = match signal.as_ref() {
            Signal::ImplicitReceiveMarker { reference } => {
                self.recv_markers.as_ref().and_then(|table| {
                    table.slots.iter().find_map(|slot| {
                        let RecvMarkerState::RequiredPending { ref_words } = slot.state else {
                            return None;
                        };
                        (reference.ids() == ref_words.as_slice()).then_some(ref_words)
                    })
                })
            }
            _ => None,
        };
        if let Some(service) = &self.seq_trace_generation {
            match signal.as_mut() {
                Signal::AliasMsg { token, .. } => token.admit_seq_trace_destination(service),
                Signal::Exit {
                    trace_token: Some(token),
                    ..
                } => token.metadata.admit_destination(service),
                _ => {}
            }
        }
        self.capture_literal_release_frontier(signal.as_mut());
        self.add_queued_signal_fragment_words(&signal);
        self.entries.push_back(InboxEntry::Signal(signal));
        self.any_signal_floor
            .set(self.any_signal_floor.get().min(self.entries.len() - 1));
        if let Some(reference) = implicit_marker {
            self.record_required_recv_marker(reference);
        }
        let final_state = credit.final_state;
        credit.reservation.finish();
        let literal_area_admissions = std::mem::take(&mut credit.literal_area_admissions);
        self.publish_inbox_terminal_snapshot(final_state);
        (retirement_incident, 0, literal_area_admissions)
    }

    fn publish_inbox_terminal_snapshot(&mut self, final_state: InboxPublicationSnapshot) {
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.receive_private_end = final_state.receive_private_end;
        self.priority_receive_private_end = final_state.priority_receive_private_end;
        self.receive_inner_end = final_state.receive_inner_end;
        self.priority_receive_inner_end = final_state.priority_receive_inner_end;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
    }

    pub(super) fn validate_resident_mailbox_await_candidate(
        &self,
        candidate: &ResidentMailboxAwaitCandidate,
    ) -> Result<&InboxEntry, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != candidate.generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        if !matches!(entry, InboxEntry::Message { .. }) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        Ok(entry)
    }

    pub(super) fn validate_resident_receive_candidate(
        &self,
        candidate: &ResidentReceiveCandidate,
    ) -> Result<&InboxEntry, ResidentReceiveCandidateRejection> {
        if self.receive_generation()? != candidate.generation {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        if candidate.role == ResidentReceiveCandidateRole::BeamMatch
            && candidate.index
                >= match candidate.lane {
                    ResidentReceiveLane::Priority => self.priority_receive_inner_end,
                    ResidentReceiveLane::Ordinary => self.receive_inner_end,
                }
        {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        // Priority-first chooses a fresh candidate. A retained candidate keeps
        // its original lane even when later priority traffic becomes visible.
        // Advancing that lane still invalidates its previous coordinate.
        let current = if candidate.role == ResidentReceiveCandidateRole::BeamMatch {
            match candidate.lane {
                ResidentReceiveLane::Priority => {
                    Some((ResidentReceiveLane::Priority, self.priority_save_ptr))
                }
                ResidentReceiveLane::Ordinary => self
                    .first_message_index_from(self.save_ptr)
                    .map(|index| (ResidentReceiveLane::Ordinary, index)),
            }
        } else if self.priority_save_ptr < self.priority_messages.len() {
            Some((ResidentReceiveLane::Priority, self.priority_save_ptr))
        } else {
            self.first_message_index_from(self.save_ptr)
                .map(|index| (ResidentReceiveLane::Ordinary, index))
        };
        if current != Some((candidate.lane, candidate.index)) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        let entry = match candidate.lane {
            ResidentReceiveLane::Priority => self.priority_messages.get(candidate.index),
            ResidentReceiveLane::Ordinary => self.entries.get(candidate.index),
        }
        .ok_or(ResidentReceiveCandidateRejection::Stale)?;
        if !matches!(entry, InboxEntry::Message { .. }) {
            return Err(ResidentReceiveCandidateRejection::Stale);
        }
        Ok(entry)
    }

    pub(crate) fn prepare_selected_guarded_staged_publication<'drain>(
        &mut self,
        placeholder: ExecutionWord,
        mut front: GuardedResidentStagedFront<'drain>,
        data_mode: InboxMessageDataMode,
    ) -> ResidentStagedFrontPreparation<'drain> {
        let entry = front
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match self.prepare_selected_staged_publication(placeholder, entry, data_mode) {
            Ok(publication) => {
                ResidentStagedFrontPreparation::Prepared(GuardedResidentStagedPublication {
                    front: Some(front),
                    publication: Some(publication),
                })
            }
            Err(ResidentStagedPublicationPreparationFailure::Fatal(entry)) => {
                assert!(
                    front.entry.replace(entry).is_none(),
                    "one rooted preparation rejection restores exactly one source"
                );
                ResidentStagedFrontPreparation::Fatal(front)
            }
            Err(ResidentStagedPublicationPreparationFailure::Retry(entry)) => {
                assert!(
                    front.entry.replace(entry).is_none(),
                    "one rooted preparation retry restores exactly one source"
                );
                ResidentStagedFrontPreparation::Retry(front)
            }
        }
    }

    pub(crate) fn prepare_selected_rootless_staged_publication<'drain>(
        &mut self,
        front: GuardedResidentStagedFront<'drain>,
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
        self.prepare_selected_rootless_staged_publication_with(front, |_| {})
    }

    fn prepare_selected_rootless_staged_publication_with<'drain>(
        &mut self,
        mut front: GuardedResidentStagedFront<'drain>,
        before_validate: impl FnOnce(&mut Self),
    ) -> ResidentRootlessStagedFrontPreparation<'drain> {
        if !front.is_rootless_identity() {
            return ResidentRootlessStagedFrontPreparation::Rooted(front);
        }

        if front
            .entry
            .as_ref()
            .is_some_and(StagedEntry::is_message_queue_conversion)
            && self.recv_markers.is_none()
        {
            match RecvMarkerTableBox::try_new() {
                Ok(markers) => self.recv_markers = Some(markers),
                Err(()) => return ResidentRootlessStagedFrontPreparation::Retry(front),
            }
        }

        let credit = match self.reserve_signal_credit() {
            Ok(credit) => credit,
            Err(_) => return ResidentRootlessStagedFrontPreparation::Fatal(front),
        };
        let storage = PreparedSignalTarget::storage();
        before_validate(self);
        let credit_valid = credit.reservation.validate(
            self,
            credit.final_state,
            credit
                .reservation
                .rollback
                .and_then(|rollback| rollback.snapshot.after_signal(credit.after_signal_count)),
        );
        if credit_valid.is_err() {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        }

        let signal = front.take_rootless_identity_after_prevalidation();
        let publication = PrevalidatedRootlessSignalPublication::new(credit, storage, signal);
        ResidentRootlessStagedFrontPreparation::Prepared(GuardedResidentRootlessStagedPublication {
            front: Some(front),
            publication: Some(publication),
            #[cfg(test)]
            reject_postcommit: false,
        })
    }
}

#[cfg(test)]
mod routed_fragment_tests {
    use super::*;

    fn portable_payload(
        heap: &mut dreamvm_gc::ProcessHeap,
        lease: &SchedulerTermLease,
        atoms: &dreamvm_atom_table::AtomTable,
        vm: &dreamvm_term::VmIdentityDomain,
        shape: usize,
    ) -> (ExecutionWord, dreamvm_term::PortableSmallMessage) {
        heap.with_term_scope(|mut scope| {
            let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
                let value = builder.small(31)?;
                let root = match shape {
                    0 => value,
                    1 => builder.tuple(&[value, value])?,
                    2 => builder.cons(value, value)?,
                    3 => {
                        let alias = builder.atom(erly_symbols::Atom::known("alias"))?;
                        let reference = builder.reference(vm.mint_ref([1, 2, 3]).unwrap())?;
                        let list = builder.cons(alias, reference)?;
                        let tuple = builder.tuple(&[value])?;
                        builder.tuple(&[list, tuple])?
                    }
                    _ => unreachable!(),
                };
                builder.select_result(root)
            })
            .unwrap();
            let (built, _, _, incident) = scope
                .prepare_term_build(
                    lease,
                    plan,
                    dreamvm_term::TermBuildRootMap::from_complete_inventory_ordinals(
                        0,
                        Box::new([]),
                    )
                    .unwrap(),
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    |_| Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0)),
                )
                .unwrap()
                .build()
                .unwrap()
                .into_parts();
            assert!(!incident);
            let mut word = scope.nil();
            built.publish_into(&mut word);
            (
                word,
                scope
                    .try_detach_portable_small_message(lease, word)
                    .unwrap(),
            )
        })
    }

    fn warm_portable_receiver(heap: &mut dreamvm_gc::ProcessHeap, lease: &SchedulerTermLease) {
        heap.with_term_scope(|mut scope| {
            scope
                .ensure_young_cursor_capacity_with_inventory(lease, 128, 0, false, |_| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap_or_else(|_| panic!("an empty receiver admits Young capacity"));
        });
    }

    #[test]
    fn portable_alias_inbox_installs_fitting_heap_and_fragments_without_root_inventory() {
        for warm in [true, false] {
            for fragment in [false, true] {
                for shape in 0..4 {
                    let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
                    let table = crate::ProcessTable::new(Arc::clone(&atoms));
                    let lease = table.term_domain_lease();
                    let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
                    let (original, small) = portable_payload(
                        &mut source,
                        lease,
                        &atoms,
                        table.identity_domain(),
                        shape,
                    );
                    let words = small.copy_words();
                    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
                    if warm {
                        warm_portable_receiver(&mut heap, lease);
                    }
                    let staged = ResidentStagedMessage::from_portable_small(
                        small,
                        fragment,
                        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                            "system",
                        )),
                    );
                    let mode = if fragment {
                        InboxMessageDataMode::OffHeap
                    } else {
                        InboxMessageDataMode::OnHeap
                    };
                    let mut inbox = Inbox::new();
                    let prepared = inbox
                        .prepare_resident_message_publication(
                            dreamvm_term::execution_word_proof().nil(),
                            staged,
                            mode,
                        )
                        .unwrap();
                    let prepared = inbox
                        .prevalidate_resident_message_publication(prepared)
                        .unwrap();
                    let admissions = Cell::new(0);
                    let reservations = Cell::new(0);
                    let committed = heap.with_term_scope(|mut scope| {
                        let before = scope.committed_allocation_words();
                        let installed = prepared.install_for_scheduler_terminal_with_fragment_slot(
                            &mut scope, lease,
                            if fragment { None } else { Some(dreamvm_term::RegionSetIncomingMessageAllocation::new(usize::MAX)) },
                            &atoms,
                            |_| {
                                assert!(!warm && words > 0, "RootInventory must not run for fitting PortableSmallMessage");
                                admissions.set(admissions.get() + 1);
                                Ok::<_, ()>(Rootset::with_capacity(0))
                            },
                            || { reservations.set(reservations.get() + 1);
                                inbox.try_reserve_next_matched_fragment_slot_with_pending(0)
                                    .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                            },
                        ).unwrap();
                        assert_eq!(scope.committed_allocation_words() - before, words as u64);
                        installed
                    });
                    assert_eq!(admissions.get(), usize::from(!warm && words > 0));
                    assert_eq!(reservations.get(), usize::from(fragment && words > 0));
                    let SchedulerResidentInboxPostcommitKind::Message {
                        entry:
                            InboxEntry::Message {
                                term,
                                fragment_words,
                                fragment_span,
                                ..
                            },
                        ..
                    } = &committed.kind
                    else {
                        panic!("one installed message")
                    };
                    assert_eq!(*fragment_words as usize, if fragment { words } else { 0 });
                    assert_eq!(fragment_span.is_some(), fragment && words > 0);
                    source.with_term_scope(|mut source| {
                        heap.with_term_scope(|mut scope| {
                            scope
                                .with_term_ref(*term, |right| {
                                    source
                                        .with_term_ref(original, |left| {
                                            assert!(left.exact_equal(&right).unwrap())
                                        })
                                        .unwrap()
                                })
                                .unwrap();
                        })
                    });
                    inbox
                        .prepare_scheduler_resident_inbox_postcommit(committed)
                        .publish();
                    assert_eq!(inbox.message_len(), 1);
                }
            }
        }
    }

    #[test]
    fn portable_alias_signal_uses_selected_placement_without_root_inventory_on_fit() {
        for warm in [true, false] {
            for placement in [
                None,
                Some(SelectedMessagePlacement::OnHeapFragment),
                Some(SelectedMessagePlacement::OffHeapFragment),
            ] {
                for shape in 0..4 {
                    let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
                    let table = crate::ProcessTable::new(Arc::clone(&atoms));
                    let lease = table.term_domain_lease();
                    let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
                    let (original, small) = portable_payload(
                        &mut source,
                        lease,
                        &atoms,
                        table.identity_domain(),
                        shape,
                    );
                    let words = small.copy_words();
                    let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
                    if warm {
                        warm_portable_receiver(&mut heap, lease);
                    }
                    let mut recipe = ResidentSignalPublicationRecipe::from_portable_small_alias(
                        table.identity_domain().mint_ref([4, 5, 6]).unwrap(),
                        small,
                        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                            "system",
                        )),
                        false,
                    );
                    recipe.accepted_placement = placement;
                    let mut inbox = Inbox::new();
                    let prepared = inbox
                        .prepare_resident_signal_publication(
                            dreamvm_term::execution_word_proof().nil(),
                            recipe,
                        )
                        .unwrap();
                    let prepared = inbox
                        .prevalidate_resident_signal_publication(prepared)
                        .unwrap();
                    let admissions = Cell::new(0);
                    let reservations = Cell::new(0);
                    let committed = heap.with_term_scope(|mut scope| {
                        prepared.install_for_scheduler_terminal_with_fragment_slot(&mut scope, lease, &atoms,
                            |_| {
                                assert!(!warm && words > 0, "RootInventory must not run for fitting PortableSmallMessage");
                                admissions.set(admissions.get() + 1);
                                Ok::<_, ()>(Rootset::with_capacity(0))
                            },
                            || { reservations.set(reservations.get() + 1);
                                inbox.try_reserve_next_matched_fragment_slot_with_pending(0)
                                    .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                            },
                        ).unwrap()
                    });
                    let fragment = placement.is_some_and(SelectedMessagePlacement::forces_fragment)
                        && words > 0;
                    assert_eq!(admissions.get(), usize::from(!warm && words > 0));
                    assert_eq!(reservations.get(), usize::from(fragment));
                    let SchedulerResidentInboxPostcommitKind::Signal { signal, .. } =
                        &committed.kind
                    else {
                        panic!("one installed signal")
                    };
                    let Signal::AliasMsg {
                        msg: message,
                        message_data,
                        ..
                    } = &**signal
                    else {
                        panic!("an alias signal")
                    };
                    assert_eq!(
                        message_data.fragment_words as usize,
                        if fragment { words } else { 0 }
                    );
                    assert_eq!(message_data.fragment_span.is_some(), fragment);
                    source.with_term_scope(|mut source| {
                        heap.with_term_scope(|mut scope| {
                            scope
                                .with_term_ref(message.word(), |right| {
                                    source
                                        .with_term_ref(original, |left| {
                                            assert!(left.exact_equal(&right).unwrap())
                                        })
                                        .unwrap()
                                })
                                .unwrap();
                        })
                    });
                    inbox
                        .prepare_scheduler_resident_inbox_postcommit(committed)
                        .publish();
                    assert_eq!(inbox.signal_len(), 1);
                }
            }
        }
    }

    #[test]
    fn portable_alias_inbox_refusals_retain_original_message_and_allow_retry() {
        for fenced in [false, true] {
            let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
            let table = crate::ProcessTable::new(Arc::clone(&atoms));
            let lease = table.term_domain_lease();
            let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
            let (_, small) =
                portable_payload(&mut source, lease, &atoms, table.identity_domain(), 3);
            let words = small.copy_words();
            let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
            warm_portable_receiver(&mut heap, lease);
            let serial = NonZeroU64::new(1).unwrap();
            let fence = fenced.then(|| {
                heap.with_term_scope(|mut scope| scope.arm_encode_fence(lease, serial).unwrap())
            });
            let before = heap.observation();
            let mut inbox = Inbox::new();
            let staged = ResidentStagedMessage::from_portable_small(
                small,
                true,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
            );
            let prepared = inbox
                .prepare_resident_message_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    staged,
                    InboxMessageDataMode::OffHeap,
                )
                .unwrap();
            let prepared = inbox
                .prevalidate_resident_message_publication(prepared)
                .unwrap();
            let refusal = heap
                .with_term_scope(|mut scope| {
                    prepared
                        .install_for_scheduler_terminal_with_fragment_slot(
                            &mut scope,
                            lease,
                            None,
                            &atoms,
                            |_| -> Result<Rootset<'_>, ()> {
                                panic!("refusal must not admit roots")
                            },
                            || {
                                assert!(!fenced);
                                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
                            },
                        )
                        .map_err(Box::new)
                })
                .map_err(|failure| *failure);
            let Err(ResidentInboxPublicationInstallFailure::RetryMessage { failure, message }) =
                refusal
            else {
                panic!("refusal retains the portable source")
            };
            assert!(matches!(
                (&failure, fenced),
                (ResidentInboxPublicationRetry::EncodeFenced, true)
                    | (ResidentInboxPublicationRetry::RootScratchAllocation, false)
            ));
            let ResidentStagedMessageSource::PortableSmall(small) = &message.source else {
                panic!("the original portable carrier survives")
            };
            assert_eq!(small.copy_words(), words);
            assert_eq!(heap.observation(), before);
            if let Some(claim) = fence {
                heap.with_term_scope(|mut scope| {
                    scope.release_encode_fence(lease, serial, &claim).unwrap()
                });
            }
            let prepared = inbox
                .prepare_resident_message_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    message,
                    InboxMessageDataMode::OffHeap,
                )
                .unwrap();
            let prepared = inbox
                .prevalidate_resident_message_publication(prepared)
                .unwrap();
            let committed = heap.with_term_scope(|mut scope| {
                prepared
                    .install_for_scheduler_terminal_with_fragment_slot(
                        &mut scope,
                        lease,
                        None,
                        &atoms,
                        |_| -> Result<Rootset<'_>, ()> { panic!("retry must not admit roots") },
                        || {
                            inbox
                                .try_reserve_next_matched_fragment_slot_with_pending(0)
                                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                        },
                    )
                    .unwrap()
            });
            inbox
                .prepare_scheduler_resident_inbox_postcommit(committed)
                .publish();
            assert_eq!(inbox.message_len(), 1);
        }
    }

    #[test]
    fn portable_alias_signal_fence_and_fragment_refusal_preserve_recipe_for_retry() {
        for fenced in [false, true] {
            let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
            let table = crate::ProcessTable::new(Arc::clone(&atoms));
            let lease = table.term_domain_lease();
            let mut source = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
            let (_, small) =
                portable_payload(&mut source, lease, &atoms, table.identity_domain(), 3);
            let words = small.copy_words();
            let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
            warm_portable_receiver(&mut heap, lease);
            let serial = NonZeroU64::new(1).unwrap();
            let fence = fenced.then(|| {
                heap.with_term_scope(|mut scope| scope.arm_encode_fence(lease, serial).unwrap())
            });
            let before = heap.observation();
            let mut inbox = Inbox::new();
            let mut recipe = ResidentSignalPublicationRecipe::from_portable_small_alias(
                table.identity_domain().mint_ref([4, 5, 6]).unwrap(),
                small,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
                false,
            );
            recipe.accepted_placement = Some(SelectedMessagePlacement::OffHeapFragment);
            let prepared = inbox
                .prepare_resident_signal_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    recipe,
                )
                .unwrap();
            let prepared = inbox
                .prevalidate_resident_signal_publication(prepared)
                .unwrap();
            let refusal = heap
                .with_term_scope(|mut scope| {
                    prepared
                        .install_for_scheduler_terminal_with_fragment_slot(
                            &mut scope,
                            lease,
                            &atoms,
                            |_| -> Result<Rootset<'_>, ()> {
                                panic!("refusal must not admit roots")
                            },
                            || {
                                assert!(!fenced);
                                Err(dreamvm_term::RegionSetTermBuildRejection::Allocation)
                            },
                        )
                        .map_err(Box::new)
                })
                .map_err(|failure| *failure);
            let Err(ResidentInboxPublicationInstallFailure::RetrySignal { failure, recipe }) =
                refusal
            else {
                panic!("refusal retains the portable signal")
            };
            assert!(matches!(
                (&failure, fenced),
                (ResidentInboxPublicationRetry::EncodeFenced, true)
                    | (ResidentInboxPublicationRetry::RootScratchAllocation, false)
            ));
            let Some(ResidentSignalOwnedRoots::PortableSmall(small)) = &recipe.roots else {
                panic!("the original portable carrier survives")
            };
            assert_eq!(small.copy_words(), words);
            assert_eq!(
                recipe.accepted_placement,
                Some(SelectedMessagePlacement::OffHeapFragment)
            );
            assert_eq!(heap.observation(), before);
            if let Some(claim) = fence {
                heap.with_term_scope(|mut scope| {
                    scope.release_encode_fence(lease, serial, &claim).unwrap()
                });
            }
            let prepared = inbox
                .prepare_resident_signal_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    recipe,
                )
                .unwrap();
            let prepared = inbox
                .prevalidate_resident_signal_publication(prepared)
                .unwrap();
            let committed = heap.with_term_scope(|mut scope| {
                prepared
                    .install_for_scheduler_terminal_with_fragment_slot(
                        &mut scope,
                        lease,
                        &atoms,
                        |_| -> Result<Rootset<'_>, ()> { panic!("retry must not admit roots") },
                        || {
                            inbox
                                .try_reserve_next_matched_fragment_slot_with_pending(0)
                                .map_err(|_| dreamvm_term::RegionSetTermBuildRejection::Allocation)
                        },
                    )
                    .unwrap()
            });
            inbox
                .prepare_scheduler_resident_inbox_postcommit(committed)
                .publish();
            assert_eq!(inbox.signal_len(), 1);
        }
    }

    #[test]
    fn inbox_timeout_installs_scalars_directly_and_keeps_capacity_and_priority_fallbacks() {
        for (warm, priority, live_allocation, tight_tail) in [
            (true, false, false, false),
            (false, false, false, false),
            (true, true, false, false),
            (true, false, true, false),
            (false, false, true, false),
            (true, true, true, false),
            (true, false, false, true),
            (true, false, true, true),
        ] {
            for (index, message) in [
                OwnedTerm::portable_nil(),
                OwnedTerm::portable_empty_tuple(),
                OwnedTerm::portable_small(-7).unwrap(),
                OwnedTerm::portable_atom(erly_symbols::Atom::known("ok")),
            ]
            .into_iter()
            .enumerate()
            {
                let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
                let table = crate::ProcessTable::new(Arc::clone(&atoms));
                let lease = table.term_domain_lease();
                let reference = table.identity_domain().mint_ref([42, 0, 0]).unwrap();
                let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
                if warm {
                    heap.with_term_scope(|mut scope| {
                        scope
                            .ensure_young_cursor_capacity_with_inventory(lease, 9, 0, false, |_| {
                                Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                            })
                            .unwrap_or_else(|_| {
                                panic!("the empty heap admits its cursor capacity")
                            });
                        if tight_tail {
                            // Leave seven or eight physical words, enough for
                            // the original reference and arity-three tuple.
                            while scope.segment().has_young_cursor_capacity(9) {
                                let nil = scope.nil();
                                let _ = scope
                                    .with_young_built_term(2, 0, |cursor| {
                                        cursor.alloc_cons(nil, nil)
                                    })
                                    .unwrap()
                                    .expect("two words fit before the seven-word tail");
                            }
                            assert!(scope.segment().has_young_cursor_capacity(7));
                        }
                    });
                }
                let mut staged = ResidentStagedMessage::try_from_selected_timer_payload(
                    dreamvm_timer::SelectedTimerMessage::DeferredTimeout {
                        envelope_ref: reference.clone(),
                        message,
                    },
                )
                .unwrap();
                staged.priority = priority;
                let mut inbox = Inbox::new();
                let prepared = inbox
                    .prepare_resident_message_publication(
                        dreamvm_term::execution_word_proof().nil(),
                        staged,
                        InboxMessageDataMode::OnHeap,
                    )
                    .unwrap();
                let prepared = inbox
                    .prevalidate_resident_message_publication(prepared)
                    .unwrap();
                let admissions = Cell::new(0);
                let committed = heap.with_term_scope(|mut scope| {
                    let incoming = if live_allocation {
                        scope.incoming_message_allocation(true, 0)
                    } else {
                        None
                    };
                    prepared
                        .install_for_scheduler_terminal(&mut scope, lease, incoming, &atoms, |_| {
                            admissions.set(admissions.get() + 1);
                            Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                        })
                        .unwrap_or_else(|_| panic!("the scalar timeout installs"))
                });
                assert_eq!(admissions.get(), usize::from(!warm || priority));
                inbox
                    .prepare_scheduler_resident_inbox_postcommit(committed)
                    .publish();
                assert_eq!(inbox.message_len(), 1);
                let mut root = dreamvm_term::execution_word_proof().nil();
                inbox.visit_roots_mut(|_, word| root = *word).retain();
                heap.with_term_scope(|mut scope| {
                    scope
                        .with_term_ref(root, |tuple| {
                            assert_eq!(tuple.tuple_arity().unwrap(), Some(3));
                            assert_eq!(
                                tuple
                                    .with_tuple_element(0, |field| field.as_atom().unwrap())
                                    .unwrap(),
                                Some(Some(erly_symbols::Atom::known("timeout")))
                            );
                            assert_eq!(
                                tuple
                                    .with_tuple_element(1, |field| field
                                        .with_ordinary_ref(|value| value == &reference)
                                        .unwrap())
                                    .unwrap(),
                                Some(Some(true))
                            );
                            assert!(
                                tuple
                                    .with_tuple_element(2, |field| match index {
                                        0 => field.is_nil(),
                                        1 => field.tuple_arity().unwrap() == Some(0),
                                        2 => field.as_small() == Some(-7),
                                        3 =>
                                            field.as_atom().unwrap()
                                                == Some(erly_symbols::Atom::known("ok")),
                                        _ => unreachable!(),
                                    })
                                    .unwrap()
                                    .unwrap()
                            );
                        })
                        .unwrap();
                });
            }
        }
    }

    #[test]
    fn inbox_timeout_encode_fence_retains_recipe_for_retry() {
        let atoms = Arc::new(dreamvm_atom_table::AtomTable::default());
        let table = crate::ProcessTable::new(Arc::clone(&atoms));
        let lease = table.term_domain_lease();
        let reference = table.identity_domain().mint_ref([43, 0, 0]).unwrap();
        let mut heap = dreamvm_gc::ProcessHeap::new_in_term_domain(lease).unwrap();
        let serial = NonZeroU64::new(1).unwrap();
        let claim =
            heap.with_term_scope(|mut scope| scope.arm_encode_fence(lease, serial).unwrap());
        let before = heap.observation();
        let mut inbox = Inbox::new();
        let staged = ResidentStagedMessage::try_from_selected_timer_payload(
            dreamvm_timer::SelectedTimerMessage::DeferredTimeout {
                envelope_ref: reference.clone(),
                message: OwnedTerm::portable_small(7).unwrap(),
            },
        )
        .unwrap();
        let prepared = inbox
            .prepare_resident_message_publication(
                dreamvm_term::execution_word_proof().nil(),
                staged,
                InboxMessageDataMode::OnHeap,
            )
            .unwrap();
        let prepared = inbox
            .prevalidate_resident_message_publication(prepared)
            .unwrap();
        let message = heap.with_term_scope(|mut scope| {
            let failed = prepared.install_for_scheduler_terminal(
                &mut scope,
                lease,
                None,
                &atoms,
                |_| -> Result<Rootset<'_>, ()> { panic!("a fenced timeout must not admit roots") },
            );
            let Err(ResidentInboxPublicationInstallFailure::RetryMessage {
                failure: ResidentInboxPublicationRetry::EncodeFenced,
                message,
            }) = failed
            else {
                panic!("a fenced timeout retains its message")
            };
            message
        });
        assert_eq!(heap.observation(), before);
        assert_eq!(inbox.message_len(), 0);
        let ResidentStagedMessageSource::NativeRecipe(recipe) = &message.source else {
            panic!("the retry retains its recipe")
        };
        assert!(
            matches!(&**recipe, ResidentMessageBuildRecipe::Timeout { envelope_ref, message }
            if envelope_ref == &reference && message.as_portable_small() == Some(7))
        );
        heap.with_term_scope(|mut scope| {
            scope.release_encode_fence(lease, serial, &claim).unwrap()
        });
        let prepared = inbox
            .prepare_resident_message_publication(
                dreamvm_term::execution_word_proof().nil(),
                message,
                InboxMessageDataMode::OnHeap,
            )
            .unwrap();
        let prepared = inbox
            .prevalidate_resident_message_publication(prepared)
            .unwrap();
        let committed = heap.with_term_scope(|mut scope| {
            prepared
                .install_for_scheduler_terminal(&mut scope, lease, None, &atoms, |_| {
                    Ok::<_, core::convert::Infallible>(Rootset::with_capacity(0))
                })
                .unwrap_or_else(|_| {
                    panic!("the retained timeout installs after releasing its fence")
                })
        });
        inbox
            .prepare_scheduler_resident_inbox_postcommit(committed)
            .publish();
        assert_eq!(inbox.message_len(), 1);
    }

    #[test]
    fn selected_placement_survives_import_retry_and_mode_change() {
        for placement in [
            SelectedMessagePlacement::OnHeapAuto,
            SelectedMessagePlacement::OnHeapFragment,
        ] {
            let mut inbox = Inbox::new();
            let mut message = ResidentStagedMessage::try_from_selected_system_payload(
                OwnedTerm::portable_small(7).unwrap(),
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("system")),
            )
            .unwrap();
            message.accepted_placement = Some(placement);
            let prepared = inbox
                .prepare_resident_message_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    message,
                    InboxMessageDataMode::OffHeap,
                )
                .unwrap();
            assert_eq!(prepared.credit.data_mode, InboxMessageDataMode::OnHeap);
            let retained = restore_prepared_message(prepared);
            assert_eq!(retained.accepted_placement, Some(placement));
            let retried = inbox
                .prepare_resident_message_publication(
                    dreamvm_term::execution_word_proof().nil(),
                    retained,
                    InboxMessageDataMode::OffHeap,
                )
                .unwrap();
            assert_eq!(retried.credit.data_mode, InboxMessageDataMode::OnHeap);
            assert_eq!(retried.credit.accepted_placement, Some(placement));
        }
    }
}
