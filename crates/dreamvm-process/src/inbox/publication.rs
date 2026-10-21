//! The reservation and publication epoch protocol, including the `Inbox` side.

use super::*;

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
    root_count: usize,
}

impl ResidentSignalFoldPublicationReservation {
    /// Exact identity of the message reserved by this signal conversion.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        SelectedInboxMessageBookmark {
            priority: self.priority,
            epoch: self.reservation.epoch,
        }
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
        let prior = self
            .brand
            .issued_epoch
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |epoch| {
                epoch.checked_add(1)
            })
            .map_err(|_| ResidentInboxPublicationReservationRejection::EpochExhausted)?;
        let epoch =
            NonZeroU64::new(prior + 1).expect("the checked inbox publication epoch is never zero");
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

/// Credit-validated destination build for one system-task reply message.
#[doc(hidden)]
#[must_use = "a prevalidated system-task reply must install or retire"]
pub struct PrevalidatedResidentSystemTaskReplyPublication {
    reservation: InboxMessageInsertionReservation,
    request_id: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tag: erly_symbols::Atom,
    result: ResidentSystemTaskReplyResult,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected call trace.
#[doc(hidden)]
#[must_use = "a prevalidated call trace must install or retire"]
pub struct PrevalidatedResidentCallTracePublication {
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: ResidentTraceIdentity,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    shape: ResidentCallTraceShape,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected ordinary send trace.
#[doc(hidden)]
#[must_use = "a prevalidated send trace must install or retire"]
pub struct PrevalidatedResidentSendTracePublication {
    pub(super) reservation: InboxMessageInsertionReservation,
    pub(super) roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: dreamvm_term::Pid,
    target: Option<ResidentSendTraceTarget>,
    operation: ResidentSendTraceOperation,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one selected sequential SEND event.
#[doc(hidden)]
#[must_use = "a prevalidated sequential SEND event must install or retire"]
pub struct PrevalidatedResidentSeqTraceSendPublication {
    generation: Option<crate::SeqTraceGenerationStamp>,
    reservation: InboxMessageInsertionReservation,
    roots: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    last_count: i64,
    serial: i64,
    sender: dreamvm_resources::SeqTraceSender,
    receiver: ResidentSeqTraceSendReceiver,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl std::fmt::Debug for PrevalidatedResidentSendTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSendTracePublication")
            .field("tracee", &self.tracee)
            .field("target", &self.target)
            .field("operation", &self.operation)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentSeqTraceSendPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSeqTraceSendPublication")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

/// Credit-validated destination build for one selected process-exit trace.
#[doc(hidden)]
#[must_use = "a prevalidated exit trace must install or retire"]
pub struct PrevalidatedResidentExitTracePublication {
    reservation: InboxMessageInsertionReservation,
    reason: Option<Vec<OwnedTerm>>,
    plan: Option<PreparedTermBuildPlan>,
    tracee: dreamvm_term::Pid,
    timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    output: ExecutionWord,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

/// Credit-validated destination build for one sequential-trace receive event.
#[doc(hidden)]
#[must_use = "a prevalidated receive trace must install or retire"]
pub struct PrevalidatedResidentSeqTraceReceivePublication {
    pub(super) generation: Option<crate::SeqTraceGenerationStamp>,
    pub(super) reservation: InboxMessageInsertionReservation,
    pub(super) roots: Option<Vec<OwnedTerm>>,
    pub(super) plan: Option<PreparedTermBuildPlan>,
    pub(super) last_count: i64,
    pub(super) serial: i64,
    pub(super) sender: Option<dreamvm_resources::SeqTraceSender>,
    pub(super) receiver: ResidentSeqTraceEventTarget,
    pub(super) timestamp: dreamvm_trace::message::TraceTimestampSnapshot,
    pub(super) output: ExecutionWord,
    pub(super) _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl std::fmt::Debug for PrevalidatedResidentSeqTraceReceivePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSeqTraceReceivePublication")
            .field("last_count", &self.last_count)
            .field("serial", &self.serial)
            .field("sender", &self.sender)
            .field("receiver", &self.receiver)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentCallTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentCallTracePublication")
            .field("tracee", &self.tracee)
            .field("shape", &self.shape)
            .field("timestamp", &self.timestamp)
            .finish()
    }
}

impl std::fmt::Debug for PrevalidatedResidentExitTracePublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentExitTracePublication")
            .field("tracee", &self.tracee)
            .field("timestamp", &self.timestamp)
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for PrevalidatedResidentSystemTaskReplyPublication {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("PrevalidatedResidentSystemTaskReplyPublication")
            .field("tag", &self.tag)
            .field("result", &self.result)
            .finish_non_exhaustive()
    }
}

#[derive(Debug)]
pub(super) struct ResidentSignalPublicationCredit {
    pub(super) reservation: InboxPublicationReservation,
    after_signal_count: usize,
    pub(super) final_state: InboxPublicationSnapshot,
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
    reservation: InboxMessageInsertionReservation,
    payload: ExecutionWord,
    installed: bool,
    fragment_words: u32,
    _thread_bound: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl PreparedOwnerLocalDirectMessage {
    /// Exact bookmark available before the message is published.
    #[doc(hidden)]
    pub fn selected_message_bookmark(&self) -> SelectedInboxMessageBookmark {
        self.reservation.selected_message_bookmark()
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
        if built.cohort_len() != Some(1) {
            return Err(built);
        }
        self.fragment_words = u32::try_from(built.fragment_words()).unwrap_or(u32::MAX);
        let cohort = built.into_cohort().expect("one root is an output cohort");
        let value = cohort
            .into_values()
            .next()
            .expect("one copied payload has one output");
        value.publish_into(&mut self.payload);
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
}

impl PreparedOwnerLocalAliasSignal<'_> {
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
        if built.cohort_len() != Some(1) {
            return Err(built);
        }
        let Self {
            inbox,
            mut credit,
            target,
        } = self;
        let mut root = dreamvm_term::execution_word_proof().non_value();
        built
            .into_cohort()
            .expect("one copied alias payload")
            .into_values()
            .next()
            .expect("one copied output")
            .publish_into(&mut root);
        let signal = target.install([root, dreamvm_term::execution_word_proof().non_value()]);
        credit.reservation.arm_postcommit();
        let incident = inbox.publish_scheduler_resident_inbox_postcommit(
            SchedulerResidentInboxPostcommitPublication {
                kind: SchedulerResidentInboxPostcommitKind::Signal { credit, signal },
                retirement_incident: false,
                _thread_bound: std::marker::PhantomData,
            },
        );
        assert!(!incident, "a lexical alias copy retires no imported source");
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

/// Installed inbox payload owned only by the scheduler's mandatory terminal.
#[derive(Debug)]
pub(super) enum SchedulerResidentInboxPostcommitKind {
    Message {
        credit: ResidentInboxPublicationCredit,
        entry: InboxEntry,
        priority: bool,
        from: Option<dreamvm_resources::SelectedMessageFrom>,
        event_generation: Option<crate::SeqTraceGenerationStamp>,
        same_owner_arrival: Option<SameOwnerInboxArrival>,
    },
    Signal {
        credit: ResidentSignalPublicationCredit,
        signal: Box<Signal>,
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
    pub fn publish(self) -> bool {
        let Self { inbox, publication } = self;
        inbox.publish_scheduler_resident_inbox_postcommit(publication)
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
    }
}

pub(super) fn restore_prevalidated_signal(
    credit: ResidentSignalPublicationCredit,
    roots: Option<ResidentSignalOwnedRoots>,
    target: PreparedSignalTarget,
) -> ResidentSignalPublicationRecipe {
    drop(credit);
    ResidentSignalPublicationRecipe {
        roots,
        kind: target.into_recipe_kind(),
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

pub(super) fn restore_prevalidated_system_task_reply(
    publication: PrevalidatedResidentSystemTaskReplyPublication,
) -> ResidentSystemTaskReplyRecipe {
    let PrevalidatedResidentSystemTaskReplyPublication {
        reservation,
        request_id,
        plan,
        tag,
        result,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled reply retains its semantic plan"));
    ResidentSystemTaskReplyRecipe::from_prepared_parts(
        request_id.expect("an uninstalled reply retains its request identifier"),
        tag,
        result,
    )
}

pub(super) fn restore_prevalidated_call_trace(
    publication: PrevalidatedResidentCallTracePublication,
) -> ResidentCallTraceRecipe {
    let PrevalidatedResidentCallTracePublication {
        reservation,
        roots,
        plan,
        tracee,
        timestamp,
        shape,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled call trace retains its semantic plan"));
    ResidentCallTraceRecipe::from_prepared_parts(
        roots.expect("an uninstalled call-trace event retains its roots"),
        tracee,
        timestamp,
        shape,
    )
}

pub(super) fn restore_prevalidated_send_trace(
    publication: PrevalidatedResidentSendTracePublication,
) -> ResidentSendTraceRecipe {
    let PrevalidatedResidentSendTracePublication {
        reservation,
        roots,
        plan,
        tracee,
        target,
        operation,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled send trace retains its semantic plan"));
    ResidentSendTraceRecipe::from_prepared_parts(
        roots.expect("an uninstalled send trace retains its message root"),
        tracee,
        target,
        operation,
        timestamp,
    )
}

pub(super) fn restore_prevalidated_seq_trace_send(
    publication: PrevalidatedResidentSeqTraceSendPublication,
) -> ResidentSeqTraceSendRecipe {
    let PrevalidatedResidentSeqTraceSendPublication {
        generation,
        reservation,
        roots,
        plan,
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled seq SEND retains its semantic plan"));
    ResidentSeqTraceSendRecipe::from_prepared_parts(
        roots.expect("an uninstalled seq SEND retains both selected roots"),
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
    )
    .with_generation(generation)
}

pub(super) fn restore_prevalidated_exit_trace(
    publication: PrevalidatedResidentExitTracePublication,
) -> ResidentExitTraceRecipe {
    let PrevalidatedResidentExitTracePublication {
        reservation,
        reason,
        plan,
        tracee,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled exit trace retains its semantic plan"));
    ResidentExitTraceRecipe::from_prepared_parts(
        reason.expect("an uninstalled exit trace retains its selected reason"),
        tracee,
        timestamp,
    )
}

pub(super) fn restore_prevalidated_seq_trace_receive(
    publication: PrevalidatedResidentSeqTraceReceivePublication,
) -> ResidentSeqTraceReceiveRecipe {
    let PrevalidatedResidentSeqTraceReceivePublication {
        generation,
        reservation,
        roots,
        plan,
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
        output: _,
        _thread_bound: _,
    } = publication;
    drop(reservation);
    drop(plan.expect("an uninstalled receive trace retains its semantic plan"));
    ResidentSeqTraceReceiveRecipe::from_prepared_parts(
        roots.expect("an uninstalled receive trace retains both selected roots"),
        last_count,
        serial,
        sender,
        receiver,
        timestamp,
    )
    .with_generation(generation)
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
            Self::SystemTaskReply(publication) => StagedEntry::ResidentSystemTaskReply(
                restore_prevalidated_system_task_reply(publication),
            ),
            Self::CallTrace(publication) => {
                StagedEntry::ResidentCallTrace(restore_prevalidated_call_trace(publication))
            }
            Self::SendTrace(publication) => {
                StagedEntry::ResidentSendTrace(restore_prevalidated_send_trace(publication))
            }
            Self::SeqTraceSend(publication) => {
                StagedEntry::ResidentSeqTraceSend(restore_prevalidated_seq_trace_send(publication))
            }
            Self::ExitTrace(publication) => {
                StagedEntry::ResidentExitTrace(restore_prevalidated_exit_trace(publication))
            }
            Self::SeqTraceReceive(publication) => StagedEntry::ResidentSeqTraceReceive(
                restore_prevalidated_seq_trace_receive(publication),
            ),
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
        let Self {
            mut credit,
            source,
            mut payload,
            mut token,
            priority,
            from,
            _thread_bound: _,
        } = self;
        let same_owner_arrival = match &source {
            ResidentStagedMessageSource::SameOwner(arrival) => Some(arrival.clone()),
            _ => None,
        };
        let mut fragment_words = 0usize;
        let retirement_incident = match source {
            ResidentStagedMessageSource::SameOwner(_) => {
                if !matches!(token, ResidentInboxMsgToken::Nil)
                    || heap.with_term_ref(payload, |_| ()).is_err()
                {
                    return Err(ResidentInboxPublicationInstallFailure::MessagePreparation);
                }
                false
            }
            ResidentStagedMessageSource::Owned(roles) => {
                let mut roles = Some(roles);
                let owner_nil = heap.nil();
                let mut outputs = [owner_nil; 2];
                let root_count = 1 + usize::from(token.live_label().is_some());
                let commit = match heap.try_install_nonmoving_incoming_message_batch(
                    lease,
                    &mut roles,
                    |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                    incoming_message_allocation,
                    &mut outputs[..root_count],
                ) {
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
                        installer
                            .with_incoming_message_allocation(incoming_message_allocation)
                            .install_import_batch()
                            .map_err(ResidentInboxPublicationInstallFailure::Install)?
                    }
                    Ok(Err(failure)) => {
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
                commit.retirement_incident
            }
        };
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: payload,
                    token,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: u32::try_from(fragment_words).unwrap_or(u32::MAX),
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

impl PrevalidatedResidentSystemTaskReplyPublication {
    /// Build and install one reply under the requester's complete inventory.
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
            mut request_id,
            mut plan,
            tag,
            result,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut request_id,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySystemTaskReply {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: ResidentSystemTaskReplyRecipe::from_prepared_parts(
                            request_id.expect("inventory rejection retains the request identifier"),
                            tag,
                            result,
                        ),
                    },
                );
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySystemTaskReply {
                        failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                        recipe: ResidentSystemTaskReplyRecipe::from_prepared_parts(
                            request_id.expect("scratch rejection retains the request identifier"),
                            tag,
                            result,
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::SystemTaskReplyPreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "a system-task reply cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentCallTracePublication {
    /// Build and install one call event under the tracer's complete inventory.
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
            tracee,
            timestamp,
            shape,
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
                return Err(ResidentInboxPublicationInstallFailure::RetryCallTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: ResidentCallTraceRecipe::from_prepared_parts(
                        roots
                            .take()
                            .expect("an uninstalled call-trace event retains its roots"),
                        tracee,
                        timestamp,
                        shape,
                    ),
                });
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryCallTrace {
                    failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                    recipe: ResidentCallTraceRecipe::from_prepared_parts(
                        roots
                            .take()
                            .expect("an uninstalled call-trace event retains its roots"),
                        tracee,
                        timestamp,
                        shape,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::CallTracePreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "a call trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentExitTracePublication {
    /// Build and install one exit event under the tracer's complete inventory.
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
            mut reason,
            mut plan,
            tracee,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let installer = match heap.prepare_guarded_owned_term_term_build(
            lease,
            &mut reason,
            &mut plan,
            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
            admit,
        ) {
            Ok(installer) => installer,
            Err(ProcessRegionOwnedTermTermBuildPreparationFailure::Inventory(failure)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryExitTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: ResidentExitTraceRecipe::from_prepared_parts(
                        reason.expect("inventory rejection retains the trace reason"),
                        tracee,
                        timestamp,
                    ),
                });
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetryExitTrace {
                    failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                    recipe: ResidentExitTraceRecipe::from_prepared_parts(
                        reason.expect("scratch rejection retains the trace reason"),
                        tracee,
                        timestamp,
                    ),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::ExitTracePreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "an exit trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSendTracePublication {
    /// Build and install one ordinary send event under the tracer inventory.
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
            tracee,
            target,
            operation,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSendTraceRecipe::from_prepared_parts(
                roots,
                tracee.clone(),
                target.clone(),
                operation,
                timestamp,
            )
        };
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
                return Err(ResidentInboxPublicationInstallFailure::RetrySendTrace {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: restore(roots.expect("inventory rejection retains the send root")),
                });
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySendTrace {
                    failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                    recipe: restore(roots.expect("scratch rejection retains the send root")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => return Err(ResidentInboxPublicationInstallFailure::SendTracePreparation),
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "a send trace cannot use DOWN metadata"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: None,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSeqTraceSendPublication {
    /// Build and install one sequential SEND under the tracer inventory.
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
            generation,
            reservation,
            mut roots,
            mut plan,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSeqTraceSendRecipe::from_prepared_parts(
                roots,
                last_count,
                serial,
                sender.clone(),
                receiver.clone(),
                timestamp,
            )
            .with_generation(generation.clone())
        };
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
                return Err(ResidentInboxPublicationInstallFailure::RetrySeqTraceSend {
                    failure: ResidentInboxPublicationRetry::Inventory(failure),
                    recipe: restore(roots.expect("inventory rejection retains seq SEND roots")),
                });
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(ResidentInboxPublicationInstallFailure::RetrySeqTraceSend {
                    failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                    recipe: restore(roots.expect("scratch rejection retains seq SEND roots")),
                });
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => return Err(ResidentInboxPublicationInstallFailure::SeqTraceSendPreparation),
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "a seq SEND cannot use DOWN metadata"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: generation,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSeqTraceReceivePublication {
    /// Build and install one receive event under the tracer's complete inventory.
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
            generation,
            reservation,
            mut roots,
            mut plan,
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            mut output,
            _thread_bound: _,
        } = self;
        let restore = |roots: Vec<OwnedTerm>| {
            ResidentSeqTraceReceiveRecipe::from_prepared_parts(
                roots,
                last_count,
                serial,
                sender.clone(),
                receiver.clone(),
                timestamp,
            )
            .with_generation(generation.clone())
        };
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
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: restore(
                            roots.expect("inventory rejection retains both receive-trace roots"),
                        ),
                    },
                );
            }
            Err(refusal @ (ProcessRegionOwnedTermTermBuildPreparationFailure::RootScratchAllocationFailure
                | ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced)) => {
                drop(reservation);
                return Err(
                    ResidentInboxPublicationInstallFailure::RetrySeqTraceReceive {
                        failure: if matches!(refusal, ProcessRegionOwnedTermTermBuildPreparationFailure::EncodeFenced) {
                            ResidentInboxPublicationRetry::EncodeFenced
                        } else {
                            ResidentInboxPublicationRetry::RootScratchAllocation
                        },
                        recipe: restore(
                            roots.expect("scratch rejection retains both receive-trace roots"),
                        ),
                    },
                );
            }
            Err(
                ProcessRegionOwnedTermTermBuildPreparationFailure::TermDomain(_)
                | ProcessRegionOwnedTermTermBuildPreparationFailure::Build(_),
            ) => {
                return Err(ResidentInboxPublicationInstallFailure::SeqTraceReceivePreparation);
            }
        };
        let commit = installer
            .install()
            .map_err(ResidentInboxPublicationInstallFailure::Install)?;
        let (built, _objects, _words, retirement_incident) = commit.into_parts();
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
            "a receive trace cannot consume monitor-DOWN reservation authority"
        );
        let publication_epoch = credit.reservation.epoch;
        credit.reservation.arm_postcommit();
        Ok(SchedulerResidentInboxPostcommitPublication {
            kind: SchedulerResidentInboxPostcommitKind::Message {
                credit,
                entry: InboxEntry::Message {
                    term: output,
                    token: ResidentInboxMsgToken::Undefined,
                    publication_epoch: Some(publication_epoch),
                    fragment_words: 0,
                },
                priority,
                from: None,
                event_generation: generation,
                same_owner_arrival: None,
            },
            retirement_incident,
            _thread_bound: std::marker::PhantomData,
        })
    }
}

impl PrevalidatedResidentSignalPublication {
    /// Recover one rootless identity signal which never entered publication.
    #[doc(hidden)]
    pub fn into_identity_staged_entry(self) -> StagedEntry {
        let Self {
            credit,
            roots,
            target,
            _thread_bound: _,
        } = self;
        drop(credit);
        assert!(
            roots.is_none(),
            "an identity publication retains no term roots"
        );
        let PreparedSignalTarget::Zero { storage: _, signal } = target else {
            unreachable!("an identity publication retains one scalar target")
        };
        StagedEntry::Signal(Box::new(StagedSignal::from_identity_signal(signal)))
    }

    #[allow(
        clippy::result_large_err,
        reason = "rooted rejection returns the original prepared publication without another allocation"
    )]
    pub(crate) fn into_rootless_scheduler_postcommit(
        self,
    ) -> Result<SchedulerResidentInboxPostcommitPublication, Self> {
        let Self {
            mut credit,
            roots,
            target,
            _thread_bound: _,
        } = self;
        match (roots, target) {
            (
                None,
                PreparedSignalTarget::Zero {
                    mut storage,
                    signal,
                },
            ) => {
                *storage = signal;
                credit.reservation.arm_postcommit();
                Ok(SchedulerResidentInboxPostcommitPublication {
                    kind: SchedulerResidentInboxPostcommitKind::Signal {
                        credit,
                        signal: storage,
                    },
                    retirement_incident: false,
                    _thread_bound: std::marker::PhantomData,
                })
            }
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
        let Self {
            mut credit,
            roots: owned,
            target,
            _thread_bound: _,
        } = self;
        let root_count = target.root_count();
        let mut retirement_incident = false;
        let owner_nil = heap.nil();
        let mut outputs = [owner_nil; 2];
        if let Some(owned) = owned {
            match owned {
                ResidentSignalOwnedRoots::Cohort(owned) => {
                    let mut owned = Some(owned);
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
                    let commit = installer
                        .install()
                        .map_err(ResidentInboxPublicationInstallFailure::Install)?;
                    retirement_incident = commit.retirement_incident;
                }
                ResidentSignalOwnedRoots::Batch(roles) => {
                    let mut roles = Some(roles);
                    let commit = match heap.try_install_nonmoving_owned_inbox_batch(
                        lease,
                        &mut roles,
                        |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        &mut outputs[..root_count],
                    ) {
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
                            installer
                                .install_import_batch()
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
                }
            }
        } else {
            match heap.admit_guarded_resident_inbox_roots(lease, admit) {
                Ok(roots) => drop(roots),
                Err(ProcessRegionFragmentInstallPreparationFailure::Inventory(failure)) => {
                    return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                        failure: ResidentInboxPublicationRetry::Inventory(failure),
                        recipe: restore_prevalidated_signal(credit, None, target),
                    });
                }
                Err(ProcessRegionFragmentInstallPreparationFailure::EncodeFenced) => {
                    return Err(ResidentInboxPublicationInstallFailure::RetrySignal {
                        failure: ResidentInboxPublicationRetry::EncodeFenced,
                        recipe: restore_prevalidated_signal(credit, None, target),
                    });
                }
                Err(
                    ProcessRegionFragmentInstallPreparationFailure::TermDomain(_)
                    | ProcessRegionFragmentInstallPreparationFailure::RootScratchAllocationFailure,
                ) => return Err(ResidentInboxPublicationInstallFailure::SignalPreparation),
            }
        }
        let signal = target.install(outputs);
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
            token: DeferredSignalToken::Owned {
                purpose,
                monitor_down: None,
            },
            epoch: publication.reservation.epoch,
        });
        self.entries
            .push_back(InboxEntry::Signal(publication.marker));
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
        let index = (0..self.entries.len())
            .find(|&index| matches!(self.entries[index], InboxEntry::Signal(_)))?;
        let InboxEntry::Signal(signal) = &self.entries[index] else {
            unreachable!("the selected deferred scan found a signal")
        };
        let Signal::DeferredMessage { id, .. } = signal.as_ref() else {
            return None;
        };
        Some((index, *id))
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
        let root_count =
            publication.map_or(message_count, |message| message.token.final_root_count());
        let after_counts = self
            .message_counts
            .checked_add(if converted { 0 } else { message_count }, root_count)
            .ok_or(())?;
        let signal_count = self.signal_count.checked_sub(1).ok_or(())?;
        let removals = self
            .removals
            .checked_add(u64::from(message_count > 1 || priority))
            .ok_or(())?;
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
    ) -> Option<SelectedInboxMessageBookmark> {
        self.publish_deferred_message_outputs(reservation, messages, None)
    }

    #[doc(hidden)]
    pub fn publish_deferred_signal_message(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        message: ExecutionWord,
        label: Option<ExecutionWord>,
    ) -> Option<SelectedInboxMessageBookmark> {
        self.publish_deferred_message_outputs(reservation, &[message], label)
    }

    fn publish_deferred_message_outputs(
        &mut self,
        reservation: DeferredMessagePublicationReservation,
        messages: &[ExecutionWord],
        label: Option<ExecutionWord>,
    ) -> Option<SelectedInboxMessageBookmark> {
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
        let (token, epoch) = publication
            .map_or((ResidentInboxMsgToken::Undefined, None), |message| {
                (message.token.finish(label), Some(message.epoch))
            });
        let bookmark = epoch.map(|epoch| SelectedInboxMessageBookmark {
            priority: reservation.priority,
            epoch,
        });
        let entry = InboxEntry::Message {
            term: messages[0],
            token,
            publication_epoch: epoch,
            fragment_words: 0,
        };
        if reservation.priority {
            self.entries
                .remove(reservation.index)
                .expect("the original placeholder remains");
            self.adjust_markers_for_ordinary_removal(reservation.index);
            // Deferred data can finish after later priority publications. Its
            // original epoch restores that accepted order; no new receive marker
            // can be created while this owner's pending data blocks bytecode.
            let epoch = epoch.expect("a converted priority signal retains its publication");
            let index = self
                .priority_messages
                .iter()
                .position(|entry| {
                    matches!(entry,
                InboxEntry::Message { publication_epoch: Some(later), .. } if *later > epoch)
                })
                .unwrap_or(self.priority_messages.len());
            self.priority_messages.insert(index, entry);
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
                    fragment_words: 0,
                },
            );
            self.adjust_markers_for_ordinary_insertion(reservation.index + offset);
        }
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        bookmark
    }

    /// Reserve the exact message conversion of one resident signal marker.
    pub(crate) fn reserve_resident_signal_fold_publication(
        &mut self,
        generation: core::num::NonZeroU64,
        priority: bool,
        root_count: usize,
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
            removals: if priority {
                snapshot.removals.checked_add(1).ok_or(())?
            } else {
                snapshot.removals
            },
        };
        Ok(ResidentSignalFoldPublicationReservation {
            reservation: reservation.seal(snapshot),
            final_state,
            index,
            generation,
            monitor_down,
            priority,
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
        **signal = Signal::DeferredMessage {
            id,
            publication: Some(DeferredSignalMessage {
                priority: reservation.priority,
                token,
                epoch: reservation.reservation.epoch,
            }),
        };
        self.message_counts = self
            .message_counts
            .checked_add(1, 0)
            .expect("the reservation already admitted the logical message credit");
        self.deferred_message_count = self
            .deferred_message_count
            .checked_add(1)
            .expect("a deferred payload count is bounded by its admitted message count");
        reservation.reservation.finish();
    }

    /// Replace one exact signal-fold marker with its built resident message.
    pub(crate) fn publish_resident_signal_fold(
        &mut self,
        reservation: ResidentSignalFoldPublicationReservation,
        term: ExecutionWord,
        token: ResidentInboxMsgToken,
    ) {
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
        let entry = InboxEntry::Message {
            term,
            token: match reservation.monitor_down {
                Some(monitor_down) => {
                    ResidentInboxMsgToken::MonitorDown(monitor_down.install_token(token))
                }
                None => token,
            },
            publication_epoch: Some(reservation.reservation.epoch),
            fragment_words: 0,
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
            let removed = self
                .entries
                .remove(reservation.index)
                .expect("one signal-fold priority terminal retains its marker");
            assert!(matches!(removed, InboxEntry::Signal(_)));
            self.adjust_markers_for_ordinary_removal(reservation.index);
            self.priority_messages.push_back(entry);
        } else {
            self.entries[reservation.index] = entry;
        }
        let final_state = reservation.final_state;
        reservation.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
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
        self.reserve_message_insertion_with_monitor(token, None, priority, root_count)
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
    ) -> Result<PreparedOwnerLocalDirectMessage, InboxMessageInsertionReservationRejection> {
        let reservation =
            self.reserve_message_insertion(InboxMessageTokenPurpose::Reset, priority, 1)?;
        Ok(PreparedOwnerLocalDirectMessage {
            reservation,
            payload: placeholder,
            installed: false,
            fragment_words: 0,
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
    pub fn prepare_owner_local_alias_signal(
        &mut self,
        alias: Ref,
        from: dreamvm_resources::SelectedMessageFrom,
        priority: bool,
    ) -> Result<PreparedOwnerLocalAliasSignal<'_>, ()> {
        let after_signal_count = self.signal_count.checked_add(1).ok_or(())?;
        let reservation = self.publication_identity.reserve().map_err(|_| ())?;
        self.entries.try_reserve(1).map_err(|_| ())?;
        let snapshot = self.publication_snapshot();
        let final_state = snapshot.after_signal(after_signal_count).ok_or(())?;
        let credit = ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_signal_count,
            final_state,
        };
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
        let monitor_down = ResidentMonitorDownMessageBox::try_new(monitor_ref)
            .map_err(InboxMessageInsertionReservationRejection::Allocation)?;
        self.reserve_message_insertion_with_monitor(token, Some(monitor_down), priority, root_count)
    }

    fn reserve_message_insertion_with_monitor(
        &mut self,
        token: InboxMessageTokenPurpose,
        monitor_down: Option<ResidentMonitorDownMessageBox>,
        priority: bool,
        root_count: usize,
    ) -> Result<InboxMessageInsertionReservation, InboxMessageInsertionReservationRejection> {
        let expected_roots = 1 + usize::from(matches!(token, InboxMessageTokenPurpose::Install(_)));
        if root_count != expected_roots {
            return Err(InboxMessageInsertionReservationRejection::RootArity);
        }
        let Some(after) = self.message_counts.checked_add(1, root_count) else {
            return Err(InboxMessageInsertionReservationRejection::CounterOverflow);
        };
        let reservation = self
            .publication_identity
            .reserve()
            .map_err(InboxMessageInsertionReservationRejection::Reservation)?;
        let destination = if priority {
            &mut self.priority_messages
        } else {
            &mut self.entries
        };
        destination
            .try_reserve(1)
            .map_err(InboxMessageInsertionReservationRejection::Allocation)?;
        let snapshot = self.publication_snapshot();
        let final_state = snapshot
            .after_message(priority, after.0)
            .ok_or(InboxMessageInsertionReservationRejection::CounterOverflow)?;
        Ok(InboxMessageInsertionReservation {
            credit: ResidentInboxPublicationCredit {
                reservation: reservation.seal(snapshot),
                after_counts: after.0,
                final_state,
            },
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
    ) {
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
        self.publish_reserved_message_entry(credit, priority, term, token, 0);
    }

    /// Publish one inline owner-local root into its exact preadmitted lane.
    #[doc(hidden)]
    pub fn publish_owner_local_direct_message(
        &mut self,
        prepared: PreparedOwnerLocalDirectMessage,
    ) -> SelectedInboxMessageBookmark {
        let PreparedOwnerLocalDirectMessage {
            reservation,
            payload,
            installed,
            fragment_words,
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
        self.publish_reserved_message_entry(
            credit,
            priority,
            payload,
            ResidentInboxMsgToken::Nil,
            fragment_words,
        );
        bookmark
    }

    fn publish_reserved_message_entry(
        &mut self,
        credit: ResidentInboxPublicationCredit,
        priority: bool,
        term: ExecutionWord,
        mut token: ResidentInboxMsgToken,
        fragment_words: u32,
    ) {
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
        let entry = InboxEntry::Message {
            term,
            token,
            publication_epoch: Some(credit.reservation.epoch),
            fragment_words,
        };
        if priority {
            self.priority_messages.push_back(entry);
        } else {
            self.entries.push_back(entry);
        }
        self.queued_on_heap_fragment_words = self
            .queued_on_heap_fragment_words
            .saturating_add(fragment_words);
        let final_state = credit.final_state;
        credit.reservation.finish();
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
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
        let Some(after) = self.message_counts.checked_add(1, roots) else {
            return Err(ResidentInboxPublicationPreparationError::CounterOverflow { message });
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(ResidentInboxPublicationPreparationError::Reservation {
                    rejection,
                    message,
                });
            }
        };
        let destination = if message.priority {
            &mut self.priority_messages
        } else {
            &mut self.entries
        };
        if let Err(error) = destination.try_reserve(1) {
            return Err(ResidentInboxPublicationPreparationError::Allocation { error, message });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_message(message.priority, after.0) else {
            return Err(ResidentInboxPublicationPreparationError::CounterOverflow { message });
        };
        let reservation = reservation.seal(snapshot);
        let ResidentStagedMessage {
            source,
            token,
            priority,
            from,
        } = message;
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
            credit: ResidentInboxPublicationCredit {
                reservation,
                after_counts: after.0,
                final_state,
            },
            source,
            payload: placeholder,
            token,
            priority,
            from,
            _thread_bound: std::marker::PhantomData,
        })
    }

    fn prepare_resident_system_task_reply_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentSystemTaskReplyRecipe,
    ) -> Result<
        PrevalidatedResidentSystemTaskReplyPublication,
        ResidentSystemTaskReplyPublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (request_id, plan, tag, result) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentSystemTaskReplyPlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentSystemTaskReplyPlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentSystemTaskReplyPublication {
            reservation,
            request_id: Some(request_id),
            plan: Some(plan),
            tag,
            result,
            output,
            _thread_bound: std::marker::PhantomData,
        })
    }

    fn prepare_resident_exit_trace_publication(
        &mut self,
        placeholder: ExecutionWord,
        recipe: ResidentExitTraceRecipe,
    ) -> Result<
        PrevalidatedResidentExitTracePublication,
        ResidentExitTracePublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentExitTracePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentExitTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (reason, plan, tracee, timestamp) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentExitTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentExitTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentExitTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentExitTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentExitTracePublication {
            reservation,
            reason: Some(reason),
            plan: Some(plan),
            tracee,
            timestamp,
            output,
            _thread_bound: std::marker::PhantomData,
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
    ) -> Result<
        PrevalidatedResidentCallTracePublication,
        ResidentCallTracePublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentCallTracePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentCallTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (roots, plan, tracee, timestamp, shape) = match recipe.into_prepared_parts() {
            Ok(parts) => parts,
            Err(ResidentCallTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentCallTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentCallTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentCallTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentCallTracePublication {
            reservation,
            roots: Some(roots),
            plan: Some(plan),
            tracee,
            timestamp,
            shape,
            output,
            _thread_bound: std::marker::PhantomData,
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
    ) -> Result<
        PrevalidatedResidentSeqTraceReceivePublication,
        ResidentSeqTraceReceivePublicationPreparationFailure,
    > {
        let output = placeholder;
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let generation = recipe.generation.clone();
        let (roots, plan, last_count, serial, sender, receiver, timestamp) =
            match recipe.into_prepared_parts() {
                Ok(parts) => parts,
                Err(ResidentSeqTraceReceivePlanPreparationFailure::Retry(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(ResidentSeqTraceReceivePlanPreparationFailure::Fatal(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        Ok(PrevalidatedResidentSeqTraceReceivePublication {
            reservation,
            generation,
            roots: Some(roots),
            plan: Some(plan),
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            output,
            _thread_bound: std::marker::PhantomData,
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
    ) -> Result<
        PrevalidatedResidentSendTracePublication,
        ResidentSendTracePublicationPreparationFailure,
    > {
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSendTracePublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentSendTracePublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let (roots, plan, tracee, target, operation, timestamp) = match recipe.into_prepared_parts()
        {
            Ok(parts) => parts,
            Err(ResidentSendTracePlanPreparationFailure::Retry(recipe)) => {
                drop(reservation);
                return Err(ResidentSendTracePublicationPreparationFailure::Retry(
                    recipe,
                ));
            }
            Err(ResidentSendTracePlanPreparationFailure::Fatal(recipe)) => {
                drop(reservation);
                return Err(ResidentSendTracePublicationPreparationFailure::Fatal(
                    recipe,
                ));
            }
        };
        Ok(PrevalidatedResidentSendTracePublication {
            reservation,
            roots: Some(roots),
            plan: Some(plan),
            tracee,
            target,
            operation,
            timestamp,
            output: placeholder,
            _thread_bound: std::marker::PhantomData,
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
    ) -> Result<
        PrevalidatedResidentSeqTraceSendPublication,
        ResidentSeqTraceSendPublicationPreparationFailure,
    > {
        let reservation =
            match self.reserve_message_insertion(InboxMessageTokenPurpose::Preserve, false, 1) {
                Ok(reservation) => reservation,
                Err(
                    InboxMessageInsertionReservationRejection::Allocation(_)
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::Busy,
                    ),
                ) => {
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(
                    InboxMessageInsertionReservationRejection::RootArity
                    | InboxMessageInsertionReservationRejection::CounterOverflow
                    | InboxMessageInsertionReservationRejection::Reservation(
                        ResidentInboxPublicationReservationRejection::EpochExhausted,
                    ),
                ) => {
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        let generation = recipe.generation.clone();
        let (roots, plan, last_count, serial, sender, receiver, timestamp) =
            match recipe.into_prepared_parts() {
                Ok(parts) => parts,
                Err(ResidentSeqTraceSendPlanPreparationFailure::Retry(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Retry(
                        recipe,
                    ));
                }
                Err(ResidentSeqTraceSendPlanPreparationFailure::Fatal(recipe)) => {
                    drop(reservation);
                    return Err(ResidentSeqTraceSendPublicationPreparationFailure::Fatal(
                        recipe,
                    ));
                }
            };
        Ok(PrevalidatedResidentSeqTraceSendPublication {
            reservation,
            generation,
            roots: Some(roots),
            plan: Some(plan),
            last_count,
            serial,
            sender,
            receiver,
            timestamp,
            output: placeholder,
            _thread_bound: std::marker::PhantomData,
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
        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(ResidentSignalPublicationPreparationError::Reservation {
                    rejection,
                    recipe,
                });
            }
        };
        if let Err(error) = self.entries.try_reserve(1) {
            return Err(ResidentSignalPublicationPreparationError::Allocation { error, recipe });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return Err(ResidentSignalPublicationPreparationError::CounterOverflow { recipe });
        };
        let reservation = reservation.seal(snapshot);
        recipe.retain_scalar_contract();
        let (roots, target) = recipe.into_prepared_signal();
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation,
                after_signal_count,
                final_state,
            },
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
        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return Err(
                ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
            );
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(rejection) => {
                return Err(
                    ResidentIdentitySignalPublicationPreparationError::Reservation {
                        rejection,
                        signal,
                    },
                );
            }
        };
        if self.entries.try_reserve(1).is_err() {
            return Err(ResidentIdentitySignalPublicationPreparationError::Allocation { signal });
        }
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return Err(
                ResidentIdentitySignalPublicationPreparationError::CounterOverflow { signal },
            );
        };
        Ok(PreparedResidentSignalPublication {
            credit: ResidentSignalPublicationCredit {
                reservation: reservation.seal(snapshot),
                after_signal_count,
                final_state,
            },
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
    ) -> Result<PrevalidatedResidentStagedPublication, ResidentStagedPublicationPreparationFailure>
    {
        match entry {
            StagedEntry::ResidentMessage(message) => {
                let prepared = match self.prepare_resident_message_publication(placeholder, message)
                {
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
                .prepare_resident_system_task_reply_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SystemTaskReply)
                .map_err(|failure| match failure {
                    ResidentSystemTaskReplyPublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSystemTaskReply(recipe),
                        )
                    }
                    ResidentSystemTaskReplyPublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSystemTaskReply(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentCallTrace(recipe) => self
                .prepare_resident_call_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::CallTrace)
                .map_err(|failure| match failure {
                    ResidentCallTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentCallTrace(recipe),
                        )
                    }
                    ResidentCallTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentCallTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSendTrace(recipe) => self
                .prepare_resident_send_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SendTrace)
                .map_err(|failure| match failure {
                    ResidentSendTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSendTrace(recipe),
                        )
                    }
                    ResidentSendTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSendTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSeqTraceSend(recipe) => self
                .prepare_resident_seq_trace_send_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SeqTraceSend)
                .map_err(|failure| match failure {
                    ResidentSeqTraceSendPublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSeqTraceSend(recipe),
                        )
                    }
                    ResidentSeqTraceSendPublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSeqTraceSend(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentExitTrace(recipe) => self
                .prepare_resident_exit_trace_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::ExitTrace)
                .map_err(|failure| match failure {
                    ResidentExitTracePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentExitTrace(recipe),
                        )
                    }
                    ResidentExitTracePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentExitTrace(recipe),
                        )
                    }
                }),
            StagedEntry::ResidentSeqTraceReceive(recipe) => self
                .prepare_resident_seq_trace_receive_publication(placeholder, recipe)
                .map(PrevalidatedResidentStagedPublication::SeqTraceReceive)
                .map_err(|failure| match failure {
                    ResidentSeqTraceReceivePublicationPreparationFailure::Retry(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Retry(
                            StagedEntry::ResidentSeqTraceReceive(recipe),
                        )
                    }
                    ResidentSeqTraceReceivePublicationPreparationFailure::Fatal(recipe) => {
                        ResidentStagedPublicationPreparationFailure::Fatal(
                            StagedEntry::ResidentSeqTraceReceive(recipe),
                        )
                    }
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
    ) -> bool {
        let SchedulerResidentInboxPostcommitPublication {
            kind,
            retirement_incident,
            _thread_bound: _,
        } = publication;
        let final_state = match kind {
            SchedulerResidentInboxPostcommitKind::Message {
                credit,
                mut entry,
                priority,
                from: _,
                event_generation,
                same_owner_arrival,
            } => {
                if let Some(arrival) = same_owner_arrival {
                    if let InboxEntry::Message { fragment_words, .. } = &mut entry {
                        *fragment_words = self.same_owner_arrival_fragment_words(&arrival);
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
                    return retirement_incident;
                }
                if let (Some(service), InboxEntry::Message { token, .. }) =
                    (&self.seq_trace_generation, &mut entry)
                {
                    token.admit_seq_trace_destination(service);
                }
                let fragment_words = match &entry {
                    InboxEntry::Message { fragment_words, .. } => *fragment_words,
                    _ => 0,
                };
                if priority {
                    self.priority_messages.push_back(entry);
                } else {
                    self.entries.push_back(entry);
                }
                self.queued_on_heap_fragment_words = self
                    .queued_on_heap_fragment_words
                    .saturating_add(fragment_words);
                let final_state = credit.final_state;
                credit.reservation.finish();
                final_state
            }
            SchedulerResidentInboxPostcommitKind::Signal { credit, mut signal } => {
                if let Some(service) = &self.seq_trace_generation {
                    match signal.as_mut() {
                        Signal::AliasMsg { token, .. } => {
                            token.admit_seq_trace_destination(service)
                        }
                        Signal::Exit {
                            trace_token: Some(token),
                            ..
                        } => token.metadata.admit_destination(service),
                        _ => {}
                    }
                }
                self.entries.push_back(InboxEntry::Signal(signal));
                let final_state = credit.final_state;
                credit.reservation.finish();
                final_state
            }
        };
        self.save_ptr = final_state.save_ptr;
        self.priority_save_ptr = final_state.priority_save_ptr;
        self.message_counts.0 = final_state.message_counts;
        self.deferred_message_count = final_state.deferred_message_count;
        self.signal_count = final_state.signal_count;
        self.signal_floor = final_state.signal_floor;
        self.removals = final_state.removals;
        retirement_incident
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
        let current = if self.priority_save_ptr < self.priority_messages.len() {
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
    ) -> ResidentStagedFrontPreparation<'drain> {
        let entry = front
            .entry
            .take()
            .expect("an active staged-front claim retains one entry");
        match self.prepare_selected_staged_publication(placeholder, entry) {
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

        let Some(after_signal_count) = self.signal_count.checked_add(1) else {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        };
        let reservation = match self.publication_identity.reserve() {
            Ok(reservation) => reservation,
            Err(_) => return ResidentRootlessStagedFrontPreparation::Fatal(front),
        };
        if self.entries.try_reserve(1).is_err() {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        }
        let storage = PreparedSignalTarget::storage();
        let snapshot = self.publication_snapshot();
        let Some(final_state) = snapshot.after_signal(after_signal_count) else {
            return ResidentRootlessStagedFrontPreparation::Fatal(front);
        };
        let credit = ResidentSignalPublicationCredit {
            reservation: reservation.seal(snapshot),
            after_signal_count,
            final_state,
        };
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
        let publication = PrevalidatedResidentSignalPublication {
            credit,
            roots: None,
            target: PreparedSignalTarget::Zero { storage, signal },
            _thread_bound: std::marker::PhantomData,
        };
        ResidentRootlessStagedFrontPreparation::Prepared(GuardedResidentRootlessStagedPublication {
            front: Some(front),
            publication: Some(publication),
            #[cfg(test)]
            reject_postcommit: false,
        })
    }
}
