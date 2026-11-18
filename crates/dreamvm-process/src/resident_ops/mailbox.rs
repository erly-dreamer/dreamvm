//! Mailbox receive, removal, fiber receive and send-source mechanics.

use super::*;

/// Completed resident receive progression for one exact BEAM loop_rec instruction.
#[derive(Debug, PartialEq, Eq)]
pub enum LoopRecResidentStep {
    /// A candidate is ready (or none found in mailbox), with reduction charge info.
    Ready {
        /// Selected candidate if an inner message was available.
        candidate: Option<crate::ResidentReceiveCandidate>,
        /// Whether reductions must be charged for an outer-queue fetch.
        charge_fetch: bool,
    },
    /// Execution must pause for signal service at instruction boundary.
    SignalService {
        /// Whether reductions must be charged for an outer-queue fetch.
        charge_fetch: bool,
    },
}

/// Result of attempting to remove a tokenless receive candidate from the current process mailbox.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TokenlessReceiveRemoval {
    /// The candidate was not removed (e.g. stale candidate, unavailable timer owner, or seq trace token active).
    NotRemoved,
    /// The candidate was successfully removed, and the process has neither GC request nor fragment words.
    RemovedNoGcPressure,
    /// The candidate was successfully removed, but the process has GC request or fragment words that warrant checking GC pressure.
    RemovedCheckGc,
}

impl TokenlessReceiveRemoval {
    /// True when the message was removed from the mailbox.
    #[inline]
    #[must_use]
    pub const fn is_removed(&self) -> bool {
        matches!(self, Self::RemovedNoGcPressure | Self::RemovedCheckGc)
    }

    /// True when the message was removed and no inbox/process flags GC pressure is present.
    #[inline]
    #[must_use]
    pub const fn is_no_gc_pressure(&self) -> bool {
        matches!(self, Self::RemovedNoGcPressure)
    }
}

impl std::ops::Not for TokenlessReceiveRemoval {
    type Output = bool;

    #[inline]
    fn not(self) -> bool {
        !self.is_removed()
    }
}

impl PartialEq<bool> for TokenlessReceiveRemoval {
    #[inline]
    fn eq(&self, other: &bool) -> bool {
        self.is_removed() == *other
    }
}

impl PartialEq<TokenlessReceiveRemoval> for bool {
    #[inline]
    fn eq(&self, other: &TokenlessReceiveRemoval) -> bool {
        *self == other.is_removed()
    }
}

/// Why one selected native mailbox message could not detach atomically.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentNativeMailboxTakeFailure {
    /// One bounded unit completed while the exact inbox candidate remains.
    Pending,
    /// Another purpose owns the process's distinct native-mailbox slot.
    SlotOccupied,
    /// The payload and optional live trace label could not become one owned
    /// cohort while the source entry remained installed.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required a cold receiver state allocation which
    /// could not be prepared before source removal.
    ColdState(std::collections::TryReserveError),
    /// The native dictionary's bucket roots did not match its checked term
    /// graph while its original heap remained available.
    Dictionary,
    /// The retained rootless candidate no longer names the mailbox front.
    StaleCandidate,
    /// The resident candidate could not be lent as a valid selected term.
    Term(RegionSetTermRefRejection),
    /// The candidate's exact ref position could not be projected.
    Projection(RegionSetTermProjectionRejection),
}

impl ResidentNativeMailboxTakeFailure {
    /// Whether the unchanged source can be retried after temporary refusal.
    #[doc(hidden)]
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Pending | Self::SlotOccupied | Self::ColdState(_) | Self::StaleCandidate => true,
            Self::Detach(failure) => native_mailbox_detach_failure_is_allocation_retry(failure),
            Self::Projection(dreamvm_term::RegionSetTermProjectionRejection::Allocation) => true,
            Self::Dictionary | Self::Term(_) | Self::Projection(_) => false,
        }
    }
}

/// Original native process metadata detached under its existing heap loan.
#[doc(hidden)]
pub struct ResidentNativeSysMetadata {
    /// The exact admitting parent; a root retains no parent.
    pub parent: Option<Pid>,
    /// Alternating original key and value owners, in dictionary order.
    pub dictionary_roles: Vec<OwnedTerm>,
}

/// Original-owner classification retained with a native service message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentNativeMessageKind {
    /// Ordinary mailbox input, including exits from unrelated links.
    Message,
    /// The exact original parent's trapped exit.
    ParentExit,
}

pub(super) enum NativeMailboxTaken {
    Message(
        OwnedTerm,
        Option<crate::OwnedSeqTraceToken>,
        Option<(usize, ResidentFiberReceiveMatchKind)>,
        ResidentNativeMessageKind,
    ),
    Metadata(ResidentNativeSysMetadata),
}

/// Physical detach work kept beside an operation result, including errors.
#[doc(hidden)]
pub struct ResidentDetachStep<T, E> {
    pub work_performed: usize,
    pub result: Result<T, E>,
}

impl<T, E> ResidentDetachStep<T, E> {
    pub(super) fn map<U>(self, map: impl FnOnce(T) -> U) -> ResidentDetachStep<U, E> {
        ResidentDetachStep {
            work_performed: self.work_performed,
            result: self.result.map(map),
        }
    }
}

/// Physical detach work kept beside the native take result, including errors.
pub type ResidentNativeMailboxTakeOutcome<T> =
    ResidentDetachStep<T, ResidentNativeMailboxTakeFailure>;

pub(super) enum ResidentNativeMailboxCandidate {
    Metadata {
        parent: Option<Pid>,
    },
    Any(ResidentReceiveCandidate, ResidentNativeMessageKind),
    Refs(
        ResidentMailboxAwaitCandidate,
        usize,
        ResidentFiberReceiveMatchKind,
        ResidentNativeMessageKind,
    ),
}

/// Exact process-owned slot generation for one bounded native mailbox take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachRequest {
    pub(crate) generation: core::num::NonZeroU64,
}

/// Bounded payload and label detach retained while the inbox entry stays put.
#[doc(hidden)]
pub struct ResidentNativeMailboxDetachSession {
    pub(super) detach: dreamvm_gc::ProcessOwnedTermCohortDetachSession,
    pub(super) candidate: ResidentNativeMailboxCandidate,
    pub(super) live_token: bool,
}

impl ResidentNativeMailboxDetachSession {
    pub(crate) fn is_ref_scan_candidate(&self) -> bool {
        matches!(&self.candidate, ResidentNativeMailboxCandidate::Refs(..))
    }

    /// Visit every duplicated candidate root retained across scheduler turns.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        self.detach.visit_roots_mut(visit);
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach.root_count()
    }

    /// Withdraw immutable owners while keeping them for post-loan retirement.
    pub(crate) fn into_cancellation(self) -> dreamvm_gc::ProcessOwnedTermCohortDetachCancellation {
        self.detach.into_cancellation()
    }
}

pub(super) fn native_mailbox_detach_failure_is_allocation_retry(
    failure: &dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
) -> bool {
    matches!(
        failure,
        dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Scratch
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Fragment(
                dreamvm_term::RegionSetFragmentDetachRejection::AllocationFailure
                    | dreamvm_term::RegionSetFragmentDetachRejection::TermDomain(
                        dreamvm_term::TermDomainClockRejection::Closing
                    )
                    | dreamvm_term::RegionSetFragmentDetachRejection::Fragment(
                        dreamvm_term::FragmentBuildRejection::ManifestStorage
                            | dreamvm_term::FragmentBuildRejection::DomainClosed
                    )
            )
            | dreamvm_gc::ProcessOwnedTermCohortDetachFailure::Cohort(
                dreamvm_term::OwnedTermCohortRejection::Storage
            )
    )
}

fn cancel_native_mailbox_detach(
    process: &mut Process,
    session: ResidentNativeMailboxDetachSession,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) {
    assert!(
        retirement.is_none(),
        "one resident loan owns one cancellation"
    );
    if session.is_ref_scan_candidate() {
        process.clear_selected_native_ref_scan();
    }
    *retirement = Some(session.into_cancellation());
}

fn retain_native_mailbox_detach(
    process: &mut Process,
    request: Option<ResidentNativeMailboxDetachRequest>,
    session: ResidentNativeMailboxDetachSession,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> Result<(), ResidentNativeMailboxTakeFailure> {
    let request = match request {
        Some(request) => request,
        None => match process.prepare_resident_native_mailbox_detach_slot() {
            Ok(request) => request,
            Err(failure) => {
                cancel_native_mailbox_detach(process, session, retirement);
                return Err(failure);
            }
        },
    };
    process.install_resident_native_mailbox_detach(request, session);
    Ok(())
}

fn retain_or_cancel_native_mailbox_detach_failure(
    process: &mut Process,
    request: Option<ResidentNativeMailboxDetachRequest>,
    session: ResidentNativeMailboxDetachSession,
    failure: dreamvm_gc::ProcessOwnedTermCohortDetachFailure,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> ResidentNativeMailboxTakeFailure {
    if native_mailbox_detach_failure_is_allocation_retry(&failure) {
        if let Err(failure) = retain_native_mailbox_detach(process, request, session, retirement) {
            return failure;
        }
    } else {
        cancel_native_mailbox_detach(process, session, retirement);
    }
    ResidentNativeMailboxTakeFailure::Detach(failure)
}

/// Why one selected BEAM receive could not prepare its infallible removal.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentReceiveRemovalPreparationFailure {
    /// The active interpreter barrier no longer names the mailbox front.
    StaleCandidate,
    /// The matched message and live label could not detach as one cohort.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// Installing a live inbound token required cold state that could not be
    /// allocated while the source entry was still intact.
    ColdState(std::collections::TryReserveError),
}

/// The fixed OTP reply position matched by one selected BEAM-fiber receive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentFiberReceiveMatchKind {
    /// A two-tuple `{Ref, Reply}` or `{[alias | Ref], Reply}`.
    Reply,
    /// A five-tuple `{'DOWN', Ref, process, Object, Reason}`.
    Down,
    /// Another tuple carrying the watched ref at the fixed OTP position.
    Other,
}

/// The scalar selection law for one selected BEAM-fiber receive pass.
///
/// `Any` selects the exact current mailbox head without inspecting its term
/// shape. `Refs` performs the fixed OTP reply and DOWN classification against
/// the supplied immutable reference set. Neither form owns a resident root.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub enum ResidentFiberReceiveSelection<'a> {
    /// Select the exact current mailbox head, regardless of term shape.
    Any,
    /// Select only a fixed OTP reply or DOWN carrying one watched reference.
    Refs(&'a [DreamRef]),
    /// Select only an alias-tagged reply or DOWN for a native request.
    AliasRequests(&'a [DreamRef]),
}

/// Why one selected BEAM-fiber candidate could not be inspected or prepared.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentFiberReceivePreparationFailure {
    /// The mailbox coordinate changed before the purpose terminal consumed it.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The candidate graph was malformed for the exact process owner.
    Projection(RegionSetTermProjectionRejection),
    /// The message and optional trace roles could not detach atomically.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required cold receiver state that could not be reserved.
    ColdState(std::collections::TryReserveError),
}

/// Allocation-complete fiber-specific wrapper around one receive removal.
///
/// The wrapper freezes the exact fiber wake timer observed before publication.
/// Commit consumes both the mailbox proof and this scalar timer identity
/// without another fallible admission.
#[doc(hidden)]
pub struct PreparedResidentFiberReceiveRemoval {
    pub(super) removal: PreparedResidentReceiveRemoval,
    pub(super) fiber_wake_timer: Option<DreamRef>,
}

/// Exact detached native match, watched-ref ordinal, reply shape, and trace token.
#[doc(hidden)]
pub type ResidentNativeOwnedMatch = (
    OwnedTerm,
    usize,
    ResidentFiberReceiveMatchKind,
    Option<crate::OwnedSeqTraceToken>,
);

/// One bounded selected BEAM-fiber candidate step.
#[doc(hidden)]
// The matched variant retains the complete preadmitted move-only cohort inline.
#[allow(clippy::large_enum_variant)]
pub enum ResidentFiberReceivePreparation {
    /// No message remains at either selected receive cursor.
    Empty,
    /// The current message did not carry a watched ref and the cursor advanced.
    Advanced,
    /// One exact match is fully detached and ready for trace-first commit.
    Matched {
        /// Rootless, allocation-complete removal and timer authority.
        removal: PreparedResidentFiberReceiveRemoval,
        /// The exact message delivered to the fiber after commit.
        message: OwnedTerm,
        /// The sole sequential receive-event copy, when a live token requests it.
        trace: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        /// Ordinal of the matching watched ref.
        watched_index: usize,
        /// Fixed protocol shape selected without exporting a resident word.
        kind: ResidentFiberReceiveMatchKind,
    },
}

/// Why one selected native mailbox-await candidate could not advance.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitPreparationFailure {
    /// The independent mailbox coordinate or removal generation changed.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The candidate graph was malformed for the exact process owner.
    Projection(RegionSetTermProjectionRejection),
}

/// One bounded step of the selected native mailbox-await scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitPreparation {
    /// Neither priority nor ordinary lane has another message.
    Empty,
    /// One unrelated message was inspected and the independent cursor advanced.
    Advanced,
    /// One watched reference matched and its message moved into the named
    /// process-owned temporary root.
    Matched {
        /// Ordinal of the matching watched reference.
        watched_index: usize,
    },
}

/// Why one selected mailbox-await message projection could not be performed.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitProjectionFailure {
    /// The requested await generation or phase no longer owns a message root.
    State,
    /// The process owner rejected the lexical message root.
    Term(RegionSetTermRefRejection),
}

/// Why one matched mailbox-await receive trace could not be prepared.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentMailboxAwaitReceiveTracePreparationFailure {
    /// The exact matched holder or inbox coordinate changed.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The message and live trace label could not detach as one cohort.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
}

/// Why one selected classic-inet mailbox candidate could not be prepared.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentInetControlMailboxPreparationFailure {
    /// The mailbox coordinate changed before the purpose terminal consumed it.
    Candidate(crate::ResidentReceiveCandidateRejection),
    /// The process owner rejected the lexical candidate projection.
    Term(RegionSetTermRefRejection),
    /// The socket-specific classifier rejected the candidate graph.
    Projection(RegionSetTermProjectionRejection),
    /// The message and optional trace roles could not detach atomically.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// A live trace label required cold receiver state before removal.
    ColdState(std::collections::TryReserveError),
}

/// Allocation-complete removal proof for one forwarded inet mailbox message.
#[doc(hidden)]
pub struct PreparedResidentInetControlForward {
    pub(super) removal: PreparedResidentReceiveRemoval,
}

/// Inert custody of one original inet forwarding removal.
#[doc(hidden)]
pub struct PreparedResidentInetControlForwardTransfer {
    removal: PreparedResidentReceiveRemovalTransfer,
}

impl PreparedResidentInetControlForward {
    /// Retain the exact original fresh receiver storage on its source.
    #[doc(hidden)]
    pub fn into_owner_transfer(
        self,
    ) -> (
        PreparedResidentInetControlForwardTransfer,
        PreparedResidentReceiveRemovalInverse,
    ) {
        let (removal, inverse) = self.removal.into_owner_transfer();
        (
            PreparedResidentInetControlForwardTransfer { removal },
            inverse,
        )
    }
}

impl PreparedResidentInetControlForwardTransfer {
    /// Preadmit the original forwarding receiver's destination storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore(
        &self,
    ) -> Result<PreparedResidentReceiveRemovalInverse, std::collections::TryReserveError> {
        self.removal.prepare_owner_restore()
    }

    /// Rejoin the original forwarding transaction after owner installation.
    #[doc(hidden)]
    pub fn restore(
        self,
        inverse: PreparedResidentReceiveRemovalInverse,
    ) -> PreparedResidentInetControlForward {
        PreparedResidentInetControlForward {
            removal: self.removal.restore(inverse),
        }
    }
}

/// One bounded selected controlling-process mailbox step.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "the forward terminal retains its preadmitted removal proof and detached message/trace cohort inline"
)]
pub enum ResidentInetControlMailboxPreparation {
    /// No message remains at either selected receive cursor.
    Empty,
    /// The current message is unrelated and the exact cursor advanced.
    Advanced,
    /// One matching message is detached and ready for receive-then-send.
    Forward {
        /// Allocation-complete exact mailbox removal proof.
        removal: PreparedResidentInetControlForward,
        /// Exact application message to forward.
        message: OwnedTerm,
        /// Sole sequential receive-event copy when the entry carried a token.
        trace: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        /// This message is TCP's closed notification and latches no-retarget.
        saw_tcp_closed: bool,
    },
}

/// Why one selected send source could not become a complete owned transaction.
#[derive(Debug)]
#[doc(hidden)]
pub enum ResidentSendSourcePreparationFailure {
    /// Exact retained role storage could not be reserved before detachment.
    Storage,
    /// The complete repeated-root cohort could not detach from the sender.
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachFailure),
    /// The detached roles violated their one-backing or exact-arity contract.
    Cohort(dreamvm_term::OwnedTermCohortRejection),
    /// The exact resident port-command tuple could not project its data role.
    Projection(RegionSetTermProjectionRejection),
    /// The already classified resident port-command tuple changed shape.
    ShapeChanged,
}

impl ResidentSendSourcePreparationFailure {
    /// Whether this refusal is allocation-only or domain-closing and may retry unchanged.
    #[must_use]
    #[doc(hidden)]
    pub fn is_allocation_retry(&self) -> bool {
        match self {
            Self::Storage => true,
            Self::Detach(failure) => native_mailbox_detach_failure_is_allocation_retry(failure),
            Self::Cohort(_) | Self::Projection(_) | Self::ShapeChanged => false,
        }
    }
}

/// One bounded step of selected send source detachment.
#[doc(hidden)]
pub enum ResidentSendSourceDetachProgress {
    /// The source requires another bounded detach step.
    Pending,
    /// Every ordered source role is ready for final publication.
    Ready,
}

/// One send-source status with its physical work receipt on every outcome.
#[doc(hidden)]
pub struct ResidentSendSourceDetachStep<
    T = ResidentSendSourceDetachProgress,
    E = ResidentSendSourcePreparationFailure,
> {
    pub work_performed: usize,
    pub result: Result<T, E>,
}

/// Exact process-owned slot generation for one bounded send detach.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct ResidentSendSourceDetachRequest {
    pub(crate) generation: core::num::NonZeroU64,
}

/// One named authored send target retained by the original request root.
///
/// The selected scheduler may construct this value only from the original
/// target-argument role under its exact active source-owner borrow. Before that
/// borrow ends, the lower detach transaction retains the target together with
/// the message in its canonical detach roots. The original request remains
/// rooted between bounded steps. An arbitrary invalid send target can therefore
/// be reported by ordinary tracing before `badarg` without retaining an
/// untracked resident word.
#[derive(Clone, Copy, Debug)]
#[doc(hidden)]
pub struct ResidentSendAuthoredTargetSource {
    word: ExecutionWord,
}

impl ResidentSendAuthoredTargetSource {
    /// Bind the original request's target-argument word under its source-owner borrow.
    #[must_use]
    #[doc(hidden)]
    pub fn from_request_rooted_word(word: ExecutionWord) -> Self {
        Self { word }
    }
}

/// Whether one selected send attempt advances and emits sequential trace.
///
/// OTP applies this at the lower delivery boundary rather than deriving it
/// from ordinary destination liveness. An expired alias still advances and
/// emits SEND even though receiver-side validation drops the payload. A dead
/// direct PID and a missing local `{Name, Node}` stop before the lower send and
/// therefore suppress both token advancement and sequential output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ResidentSendSeqTraceEffect {
    AdvanceAndEmit,
    SuppressBeforeDelivery,
}

impl ResidentSendSeqTraceEffect {
    fn advances(self) -> bool {
        matches!(self, Self::AdvanceAndEmit)
    }
}

/// Move-only ordinary-send source transaction retained across scheduler turns.
#[doc(hidden)]
pub struct ResidentSendSourceDetachSession {
    pub(super) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    pub(super) copy_seat: Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    pub(super) payload: ResidentSendDetachPayload,
    pub(super) prepared_token: Option<crate::process::PreparedResidentSeqTraceSend>,
    pub(super) defer_token_commit: bool,
    pub(super) native_local_copy: bool,
    pub(super) native_acceptance: Option<crate::PreparedResidentSendCopyAcceptance>,
    pub(super) native_token_accepted: bool,
    pub(super) native_copy_settled: bool,
    pub(super) native_label_failed: bool,
    pub(super) native_owned: Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation>,
    pub(super) ordinary_trace_messages: Vec<OwnedTerm>,
    pub(super) ordinary_trace_count: usize,
    pub(super) authored_trace_target_count: usize,
    pub(super) authored_trace_targets: Vec<OwnedTerm>,
}

/// Inert owners withdrawn from a native send for post-lease retirement.
#[doc(hidden)]
#[must_use = "retire after leaving the resident lease"]
pub struct ResidentSendSourceRetirement {
    _detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    _native_owned: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    _payload: Option<OwnedTerm>,
    _copy_seat: Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    _acceptance: Option<crate::PreparedResidentSendCopyAcceptance>,
    _token_metadata: Option<crate::ResidentSeqTraceMetadata>,
    _ordinary_trace_messages: Vec<OwnedTerm>,
    _authored_trace_targets: Vec<OwnedTerm>,
}

impl ResidentSendSourceRetirement {
    /// Release the withdrawn owners outside the resident lease.
    #[doc(hidden)]
    pub fn retire(self) -> std::thread::Result<()> {
        let Self {
            _detach,
            _native_owned,
            _payload,
            _copy_seat,
            _acceptance,
            _token_metadata,
            _ordinary_trace_messages,
            _authored_trace_targets,
        } = self;
        let mut first = None;
        for result in [
            _detach.map_or(Ok(()), |owner| owner.retire()),
            _native_owned.map_or(Ok(()), |owner| owner.retire()),
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                drop((
                    _payload,
                    _copy_seat,
                    _acceptance,
                    _token_metadata,
                    _ordinary_trace_messages,
                    _authored_trace_targets,
                ));
            })),
        ] {
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else if let Err(nested) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(incident)))
                {
                    std::mem::forget(nested);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Inert custody of the original bounded source transaction and its outputs.
/// Moving this carrier grants no root projection or destination authority.
#[doc(hidden)]
#[must_use = "source transaction custody must restore or retire"]
pub struct ResidentSendSourceDetachSessionTransfer {
    pub(super) detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachSessionTransfer>,
    pub(super) copy_seat: Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    pub(super) payload: ResidentSendDetachPayload,
    pub(super) prepared_token: Option<crate::process::PreparedResidentSeqTraceSend>,
    pub(super) defer_token_commit: bool,
    pub(super) native_local_copy: bool,
    pub(super) native_acceptance: Option<crate::PreparedResidentSendCopyAcceptance>,
    pub(super) native_token_accepted: bool,
    pub(super) native_copy_settled: bool,
    pub(super) native_label_failed: bool,
    pub(super) native_owned: Option<dreamvm_gc::ProcessSelectedOwnedSendPreparationTransfer>,
    pub(super) ordinary_trace_messages: Vec<OwnedTerm>,
    pub(super) ordinary_trace_count: usize,
    pub(super) authored_trace_target_count: usize,
    pub(super) authored_trace_targets: Vec<OwnedTerm>,
}

impl ResidentSendSourceDetachSession {
    /// Strip root and continuation authority before post-lease retirement.
    #[doc(hidden)]
    pub fn into_retirement(self) -> ResidentSendSourceRetirement {
        let Self {
            detach,
            copy_seat,
            payload,
            prepared_token,
            native_acceptance,
            native_owned,
            ordinary_trace_messages,
            authored_trace_targets,
            ..
        } = self;
        let token_metadata = prepared_token
            .as_ref()
            .map(|token| token.selected_metadata());
        let payload = match payload {
            ResidentSendDetachPayload::Owned(payload) => Some(payload),
            ResidentSendDetachPayload::Resident | ResidentSendDetachPayload::Port { .. } => None,
        };
        ResidentSendSourceRetirement {
            _detach: detach.map(|session| session.into_cancellation()),
            _native_owned: native_owned.map(|session| session.into_cancellation()),
            _payload: payload,
            _copy_seat: copy_seat,
            _acceptance: native_acceptance,
            _token_metadata: token_metadata,
            _ordinary_trace_messages: ordinary_trace_messages,
            _authored_trace_targets: authored_trace_targets,
        }
    }

    /// Whether an owned source must restart its failed resident-label detach.
    #[doc(hidden)]
    pub fn native_label_restart_needed(&self) -> bool {
        self.native_label_failed
    }

    /// Retain a failed lower traversal without ever advancing it again.
    #[doc(hidden)]
    pub fn mark_native_label_failed(&mut self) {
        assert!(matches!(self.payload, ResidentSendDetachPayload::Owned(_)));
        assert!(self.detach.is_some() && self.prepared_token.is_some());
        self.native_label_failed = true;
    }
    /// Whether the original native source requires selected local copy work.
    #[doc(hidden)]
    pub fn native_local_copy(&self) -> bool {
        self.native_local_copy
    }

    /// Observe the exact accepted target cell and token decision.
    #[doc(hidden)]
    pub fn native_send_acceptance(
        &self,
    ) -> Option<(&crate::PreparedResidentSendCopyAcceptance, bool)> {
        self.native_acceptance
            .as_ref()
            .map(|receipt| (receipt, self.native_token_accepted))
    }

    /// Retain one exact live lookup and its captured token decision.
    #[doc(hidden)]
    pub fn install_native_send_acceptance(
        &mut self,
        receipt: crate::PreparedResidentSendCopyAcceptance,
        token_accepted: bool,
    ) {
        assert!(self.native_acceptance.is_none());
        self.native_acceptance = Some(receipt);
        self.native_token_accepted = token_accepted;
    }

    /// Settle the one accepted native copy receipt before send completion.
    #[doc(hidden)]
    pub fn settle_native_copy_once(&mut self) {
        assert!(!self.native_copy_settled, "one native send settles once");
        self.native_copy_settled = true;
    }

    /// Install the immutable child in this original Process-owned session.
    #[doc(hidden)]
    pub fn install_native_owned_preparation(
        &mut self,
        preparation: dreamvm_gc::ProcessSelectedOwnedSendPreparation,
    ) {
        assert!(self.native_owned.is_none());
        self.native_owned = Some(preparation);
    }

    /// Lend the same immutable child for one bounded preparation step.
    #[doc(hidden)]
    pub fn native_owned_preparation_mut(
        &mut self,
    ) -> Option<&mut dreamvm_gc::ProcessSelectedOwnedSendPreparation> {
        self.native_owned.as_mut()
    }

    /// Withdraw the immutable child for its existing postlease cancellation.
    #[doc(hidden)]
    pub fn take_native_owned_preparation(
        &mut self,
    ) -> Option<dreamvm_gc::ProcessSelectedOwnedSendPreparation> {
        self.native_owned.take()
    }
    /// Preserve every original role, output and progress stage.
    ///
    /// # Errors
    /// Refusal retains the complete source without replaying prior work.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete source transaction"
    )]
    pub fn prepare_owner_transfer(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentSendSourceDetachSessionTransfer,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            Self,
        ),
    > {
        let storage = match self.prepare_owner_transfer_storage(scope, lease) {
            Ok(storage) => storage,
            Err(rejection) => return Err((rejection, self)),
        };
        Ok(self.into_prepared_owner_transfer(storage))
    }
}

impl ResidentSendSourceDetachSessionTransfer {
    /// Preserve every original role, output and progress stage.
    ///
    /// # Errors
    /// Refusal retains the complete source without replaying prior work.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the complete source transaction"
    )]
    pub fn restore_owner_transfer(
        self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ResidentSendSourceDetachSession,
        (
            dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
            Self,
        ),
    > {
        let storage = match self.prepare_owner_restore_storage(scope, lease) {
            Ok(storage) => storage,
            Err(rejection) => return Err((rejection, self)),
        };
        Ok(self.into_prepared_owner_restore(storage))
    }
}

pub(super) enum ResidentSendDetachPayload {
    Resident,
    Owned(OwnedTerm),
    Port {
        project_command_data: bool,
        include_message_return: bool,
    },
}

impl ResidentSendSourceDetachSession {
    /// Visit every resident root retained by the lower transaction.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        let mut visit = visit;
        if let Some(detach) = &mut self.detach {
            detach.visit_roots_mut(&mut visit);
        }
        if let Some(token) = &mut self.prepared_token {
            token.visit_label_mut(&mut visit);
        }
    }

    /// Consume the exact rooted token only in the nonyielding send terminal.
    #[doc(hidden)]
    pub fn take_deferred_send_token(
        &mut self,
    ) -> Option<crate::process::PreparedResidentSeqTraceSend> {
        if self.defer_token_commit {
            self.prepared_token.take()
        } else {
            None
        }
    }

    /// Observe the captured token's reset generation without moving its label.
    #[doc(hidden)]
    pub fn deferred_send_token_current(&self) -> Option<bool> {
        self.defer_token_commit
            .then(|| self.prepared_token.as_ref().map(|token| token.is_current()))
            .flatten()
    }

    /// Whether the completed selected source still owns its original token.
    #[doc(hidden)]
    pub fn has_deferred_send_token(&self) -> bool {
        self.defer_token_commit && self.prepared_token.is_some()
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach.as_ref().map_or(
            0,
            dreamvm_gc::ProcessOwnedTermCohortDetachSession::root_count,
        ) + usize::from(self.prepared_token.is_some())
    }
}

/// One rejected already-owned selected send source.
#[derive(Debug)]
#[doc(hidden)]
pub struct ResidentOwnedSendSourcePreparationFailure {
    source: OwnedTerm,
    failure: ResidentSendSourcePreparationFailure,
}

impl ResidentOwnedSendSourcePreparationFailure {
    /// Recover the exact unconsumed application-owned payload.
    #[doc(hidden)]
    pub fn into_parts(self) -> (OwnedTerm, ResidentSendSourcePreparationFailure) {
        (self.source, self.failure)
    }
}

/// One source-conserving selected send transaction detached under the running
/// process's complete root inventory.
#[derive(Debug)]
#[doc(hidden)]
#[must_use = "a selected send source must publish or retire"]
pub struct ResidentSendSources {
    copy_observation: Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    payload: ResidentSendFinishedPayload,
    port_return_message: Option<OwnedTerm>,
    pub(crate) ordinary_trace_messages: Vec<OwnedTerm>,
    pub(crate) seq_trace_event: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    pub(crate) authored_trace_targets: Vec<OwnedTerm>,
}

#[derive(Debug)]
pub(super) enum ResidentSendFinishedPayload {
    Process(ResidentOwnedSendPayload),
    Port(Option<OwnedTerm>),
}

/// Nonpaid source roles held while a native send prepares its paid roots.
#[doc(hidden)]
pub struct ResidentNativeSendPaidSources {
    metadata: Option<crate::ResidentSeqTraceMetadata>,
    ordinary_trace_messages: Vec<OwnedTerm>,
    seq_trace_event: Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    authored_trace_targets: Vec<OwnedTerm>,
    copy_observation: Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
}

impl ResidentNativeSendPaidSources {
    /// Whether the paid batch includes the original captured token label.
    #[doc(hidden)]
    pub fn has_label(&self) -> bool {
        self.metadata.is_some()
    }

    /// Install the observation into the preadmitted source seat.
    #[doc(hidden)]
    pub fn set_observation(&mut self, observation: dreamvm_gc::ProcessSelectedSendCopyObservation) {
        assert!(self.copy_observation.is_empty() && self.copy_observation.capacity() > 0);
        self.copy_observation.push(observation);
    }
    /// Rejoin the actual prepared payload and label with their original roles.
    #[doc(hidden)]
    pub fn restore(self, mut roles: Vec<OwnedTerm>) -> ResidentSendSources {
        let label = self.metadata.map(|metadata| {
            crate::OwnedSeqTraceToken::new(
                roles
                    .pop()
                    .expect("a native token retains its prepared label"),
                metadata,
            )
        });
        let message = roles
            .pop()
            .expect("a native send retains its prepared payload");
        assert!(
            roles.is_empty(),
            "native paid roles retain their exact cardinality"
        );
        ResidentSendSources {
            copy_observation: self.copy_observation,
            payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                message, label,
            )),
            port_return_message: None,
            ordinary_trace_messages: self.ordinary_trace_messages,
            seq_trace_event: self.seq_trace_event,
            authored_trace_targets: self.authored_trace_targets,
        }
    }
}

impl ResidentSendSources {
    /// Whether the selected local copy has a completed paid observation.
    #[doc(hidden)]
    pub fn has_selected_send_copy_observation(&self) -> bool {
        !self.copy_observation.is_empty()
    }

    /// Withdraw the original payload and token label after reserving their seat.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the complete source"
    )]
    pub fn into_native_paid_roles(
        self,
    ) -> Result<(Vec<OwnedTerm>, ResidentNativeSendPaidSources), Self> {
        let mut roles = Vec::new();
        if roles.try_reserve_exact(2).is_err() {
            return Err(self);
        }
        let Self {
            copy_observation,
            payload,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        } = self;
        let ResidentSendFinishedPayload::Process(payload) = payload else {
            unreachable!("a native selected send retains its process payload");
        };
        assert!(port_return_message.is_none());
        let (message, token) = payload.into_owned_parts();
        roles.push(message);
        let metadata = token.map(|token| {
            let (label, metadata) = token.into_parts();
            roles.push(label);
            metadata
        });
        Ok((
            roles,
            ResidentNativeSendPaidSources {
                metadata,
                ordinary_trace_messages,
                seq_trace_event,
                authored_trace_targets,
                copy_observation,
            },
        ))
    }
    /// Take the original bounded copy observation with the payload owner.
    #[doc(hidden)]
    pub fn take_selected_send_copy_observation(
        &mut self,
    ) -> Vec<dreamvm_gc::ProcessSelectedSendCopyObservation> {
        std::mem::take(&mut self.copy_observation)
    }

    /// Borrow the original event while its immutable roles are retained by
    /// the existing materialization owner throughout preparation and unwind.
    #[doc(hidden)]
    pub fn seq_trace_event(&self) -> Option<&(OwnedTerm, crate::OwnedSeqTraceToken)> {
        self.seq_trace_event.as_ref()
    }

    /// Inspect cardinality before consuming the original source cohort.
    #[doc(hidden)]
    pub fn ordinary_trace_message_count(&self) -> usize {
        self.ordinary_trace_messages.len()
    }

    /// Split the exact destination roles without exposing a resident word.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the terminal returns each exact move-only destination role in publication order"
    )]
    pub fn into_parts(
        self,
    ) -> (
        ResidentOwnedSendPayload,
        Vec<OwnedTerm>,
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        Vec<OwnedTerm>,
        Vec<dreamvm_gc::ProcessSelectedSendCopyObservation>,
    ) {
        let Self {
            copy_observation,
            payload,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        } = self;
        let ResidentSendFinishedPayload::Process(payload) = payload else {
            panic!("a port-send source must use its purpose-specific terminal")
        };
        assert!(
            port_return_message.is_none(),
            "an ordinary send cannot retain a port return role"
        );
        (
            payload,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
            copy_observation,
        )
    }

    /// Split one exact port-command cohort without exposing a resident word.
    ///
    /// The command data is the sole port-effect source. The optional whole
    /// message is present only when the lexical call returns that message.
    /// Ordinary and sequential trace roles follow in their published order.
    #[doc(hidden)]
    #[allow(
        clippy::type_complexity,
        reason = "the terminal returns each exact move-only port and trace role in publication order"
    )]
    pub fn into_port_parts(
        self,
    ) -> (
        Option<OwnedTerm>,
        Option<OwnedTerm>,
        Vec<OwnedTerm>,
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
    ) {
        let Self {
            copy_observation,
            payload,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
            authored_trace_targets,
        } = self;
        assert!(
            copy_observation.is_empty(),
            "port sends do not price selected message copies"
        );
        let ResidentSendFinishedPayload::Port(command) = payload else {
            panic!("an ordinary-send source must use its ordinary terminal")
        };
        assert!(
            authored_trace_targets.is_empty(),
            "a port send carries rootless authored trace identities"
        );
        (
            command,
            port_return_message,
            ordinary_trace_messages,
            seq_trace_event,
        )
    }
}

/// Allocation-complete selected receive removal authority.
///
/// Fresh cold storage retained only by an uncommitted receive removal.
/// The private constructor and field prevent live process state from entering
/// this preparation before the ordinary receive commit consumes it.
pub(crate) struct PreparedReceiveRareState {
    pub(super) original: crate::process::ProcessRareStateBox,
    domain: dreamvm_term::VmIdentityDomain,
}

impl PreparedReceiveRareState {
    pub(crate) fn domain(&self) -> &dreamvm_term::VmIdentityDomain {
        &self.domain
    }

    pub(crate) fn into_original(self) -> crate::process::ProcessRareStateBox {
        self.original
    }

    pub(crate) fn try_new(
        domain: dreamvm_term::VmIdentityDomain,
    ) -> Result<Self, std::collections::TryReserveError> {
        let original = crate::process::ProcessRareStateBox::try_new(domain.clone())?;
        Ok(Self { original, domain })
    }
}

/// Inert original receive-removal coordinates and fresh cold-storage recipe.
#[doc(hidden)]
pub struct PreparedResidentReceiveRemovalTransfer {
    generation: core::num::NonZeroU64,
    domain: Option<dreamvm_term::VmIdentityDomain>,
    live_token: bool,
}

/// Original fresh receive storage, retained locally until owner-transfer ACK.
#[doc(hidden)]
pub struct PreparedResidentReceiveRemovalInverse {
    prepared_rare: Option<PreparedReceiveRareState>,
}

impl PreparedResidentReceiveRemoval {
    /// Withdraw original coordinates while retaining original empty storage.
    #[doc(hidden)]
    pub fn into_owner_transfer(
        self,
    ) -> (
        PreparedResidentReceiveRemovalTransfer,
        PreparedResidentReceiveRemovalInverse,
    ) {
        let Self {
            generation,
            prepared_rare,
            live_token,
        } = self;
        let domain = prepared_rare.as_ref().map(|rare| rare.domain.clone());
        (
            PreparedResidentReceiveRemovalTransfer {
                generation,
                domain,
                live_token,
            },
            PreparedResidentReceiveRemovalInverse { prepared_rare },
        )
    }
}

impl PreparedResidentReceiveRemovalTransfer {
    /// Admit destination cold storage before consuming any heap receipt.
    #[doc(hidden)]
    pub fn prepare_owner_restore(
        &self,
    ) -> Result<PreparedResidentReceiveRemovalInverse, std::collections::TryReserveError> {
        Ok(PreparedResidentReceiveRemovalInverse {
            prepared_rare: self
                .domain
                .as_ref()
                .map(|domain| PreparedReceiveRareState::try_new(domain.clone()))
                .transpose()?,
        })
    }

    /// Restore with the original source or preadmitted destination storage.
    #[doc(hidden)]
    pub fn restore(
        self,
        inverse: PreparedResidentReceiveRemovalInverse,
    ) -> PreparedResidentReceiveRemoval {
        assert!(
            match (&self.domain, &inverse.prepared_rare) {
                (Some(domain), Some(rare)) => domain.same_vm(&rare.domain),
                (None, None) => true,
                _ => false,
            },
            "receive preparation and preadmitted inverse retain the same VM"
        );
        PreparedResidentReceiveRemoval {
            generation: self.generation,
            prepared_rare: inverse.prepared_rare,
            live_token: self.live_token,
        }
    }
}

/// Inert fiber removal with its exact original wake timer identity.
#[doc(hidden)]
pub struct PreparedResidentFiberReceiveRemovalTransfer {
    removal: PreparedResidentReceiveRemovalTransfer,
    fiber_wake_timer: Option<DreamRef>,
}

impl PreparedResidentFiberReceiveRemoval {
    /// Preserve the original receive preparation and frozen timer.
    #[doc(hidden)]
    pub fn into_owner_transfer(
        self,
    ) -> (
        PreparedResidentFiberReceiveRemovalTransfer,
        PreparedResidentReceiveRemovalInverse,
    ) {
        let Self {
            removal,
            fiber_wake_timer,
        } = self;
        let (removal, inverse) = removal.into_owner_transfer();
        (
            PreparedResidentFiberReceiveRemovalTransfer {
                removal,
                fiber_wake_timer,
            },
            inverse,
        )
    }
}

impl PreparedResidentFiberReceiveRemovalTransfer {
    /// Admit only the original receive preparation's destination storage.
    #[doc(hidden)]
    pub fn prepare_owner_restore(
        &self,
    ) -> Result<PreparedResidentReceiveRemovalInverse, std::collections::TryReserveError> {
        self.removal.prepare_owner_restore()
    }

    /// Rejoin the exact original frozen receive and timer transaction.
    #[doc(hidden)]
    pub fn restore(
        self,
        inverse: PreparedResidentReceiveRemovalInverse,
    ) -> PreparedResidentFiberReceiveRemoval {
        PreparedResidentFiberReceiveRemoval {
            removal: self.removal.restore(inverse),
            fiber_wake_timer: self.fiber_wake_timer,
        }
    }
}

/// This value contains no process word, heap coordinate, or mailbox payload.
/// The active interpreter candidate remains the sole rootless selector. After
/// trace publication settles, consuming this proof makes the exact mailbox
/// removal, token transition, cursor reset, and timer disarm infallible.
#[doc(hidden)]
pub struct PreparedResidentReceiveRemoval {
    pub(super) generation: core::num::NonZeroU64,
    pub(super) prepared_rare: Option<PreparedReceiveRareState>,
    pub(super) live_token: bool,
}

impl PreparedResidentReceiveRemoval {
    pub(super) fn tokenless(generation: core::num::NonZeroU64) -> Self {
        Self {
            generation,
            prepared_rare: None,
            live_token: false,
        }
    }
}

/// OTP's arrival rule for a current sequential-trace token: stamp the
/// receiver's counter generation, record the arriving serial as `lastcnt`,
/// raise the clock to it, and hold the token.
pub(super) fn install_arrived_seq_trace_token(
    held: &mut Option<crate::inbox::ResidentSeqTraceToken>,
    rare: &mut crate::process::ProcessRareState,
    token: crate::inbox::ResidentSeqTraceToken,
) -> ResidentSeqTraceMetadata {
    let metadata = token.metadata.clone();
    let arriving_serial = metadata.arriving_serial();
    rare.seq_trace_counter_generation = metadata.generation_stamp();
    rare.seq_trace_lastcnt = arriving_serial;
    if arriving_serial > rare.seq_trace_clock {
        rare.seq_trace_clock = arriving_serial;
    }
    *held = Some(token);
    metadata
}

pub(super) fn commit_prepared_resident_receive_payload_from(
    process: &mut Process,
    prepared: PreparedResidentReceiveRemoval,
) {
    let candidate = process
        .inbox
        .current_resident_receive_candidate(prepared.generation)
        .expect("a prepared selected receive candidate remains exact");
    let token = process.inbox.commit_resident_receive_candidate(candidate);
    commit_prepared_resident_receive_token_from(process, prepared, token);
}

pub(super) fn commit_prepared_resident_receive_token_from(
    process: &mut Process,
    prepared: PreparedResidentReceiveRemoval,
    token: ResidentInboxMsgToken,
) {
    process.push_saved_call(crate::SavedCallEvent::Receive);
    let PreparedResidentReceiveRemoval {
        generation: _,
        mut prepared_rare,
        live_token,
    } = prepared;
    match token {
        ResidentInboxMsgToken::Undefined => {
            assert!(!live_token);
            assert!(prepared_rare.is_none());
        }
        ResidentInboxMsgToken::Nil => {
            assert!(!live_token);
            assert!(prepared_rare.is_none());
            process.flags.seq_trace_token = None;
        }
        ResidentInboxMsgToken::Token(token) => {
            if !token.is_current() {
                process.retire_stale_seq_trace_state();
                return;
            }

            assert!(live_token);
            let rare = process.rare.get_or_insert_with(|| {
                prepared_rare
                    .take()
                    .expect("a live receive token preallocates missing rare state")
                    .original
            });
            install_arrived_seq_trace_token(&mut process.flags.seq_trace_token, rare, token);
        }
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("the inbox commit unwraps monitor-DOWN metadata")
        }
    }
    assert!(
        prepared_rare.is_none(),
        "a selected receive commit consumes its cold-state preparation"
    );
}

pub(super) fn commit_selected_mailbox_await_token(
    process: &mut Process,
    token: ResidentInboxMsgToken,
    live_token: bool,
    monitor: &DreamRef,
) {
    if let Some(delivered_monitor) = token.monitor_down_ref() {
        assert_eq!(
            delivered_monitor, monitor,
            "a selected mailbox await commits only its exact monitor DOWN"
        );
    }
    let token = token.into_seq_trace_token();
    match token {
        ResidentInboxMsgToken::Undefined => assert!(!live_token),
        ResidentInboxMsgToken::Nil => {
            assert!(!live_token);
            process.flags.seq_trace_token = None;
        }
        ResidentInboxMsgToken::Token(token) => {
            if !token.is_current() {
                process.retire_stale_seq_trace_state();
                return;
            }

            assert!(live_token);
            let rare = process
                .rare
                .as_deref_mut()
                .expect("one selected mailbox await retains its cold state");
            install_arrived_seq_trace_token(&mut process.flags.seq_trace_token, rare, token);
        }
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("monitor-DOWN metadata was unwrapped")
        }
    }
}

pub(super) fn commit_prepared_resident_receive_removal_from(
    process: &mut Process,
    prepared: PreparedResidentReceiveRemoval,
) -> Option<DreamRef> {
    commit_prepared_resident_receive_payload_from(process, prepared);
    process.take_armed_receive_timer()
}

pub(super) fn commit_prepared_resident_fiber_receive_removal_from(
    process: &mut Process,
    prepared: PreparedResidentFiberReceiveRemoval,
) -> Option<DreamRef> {
    let PreparedResidentFiberReceiveRemoval {
        removal,
        fiber_wake_timer,
    } = prepared;
    assert_eq!(
        process.fiber_wake_timer(),
        fiber_wake_timer.as_ref(),
        "a prepared fiber receive retains its exact wake timer"
    );
    commit_prepared_resident_receive_payload_from(process, removal);
    process.take_fiber_wake_timer()
}

pub(super) fn resident_parent_exit_kind(
    message: &RegionSetTermRef<'_>,
    parent: Option<&Pid>,
) -> Result<ResidentNativeMessageKind, RegionSetTermProjectionRejection> {
    if parent.is_none() || message.tuple_arity()? != Some(3) {
        return Ok(ResidentNativeMessageKind::Message);
    }
    let exit = message
        .with_tuple_element(0, |tag| {
            tag.atom_registry_index()
                .and_then(dreamvm_term::atom_registry::resolve)
                .is_some_and(|entry| entry.atom_index().atom().as_str() == "EXIT")
        })?
        .unwrap_or(false);
    let exact = exit
        && message
            .with_tuple_element(1, |from| from.with_pid(|pid| Some(pid) == parent))?
            .transpose()?
            .flatten()
            .unwrap_or(false);
    Ok(if exact {
        ResidentNativeMessageKind::ParentExit
    } else {
        ResidentNativeMessageKind::Message
    })
}

pub(super) fn resident_system_message_match(
    message: RegionSetTermRef<'_>,
    parent: Option<&Pid>,
) -> Result<Option<(usize, ResidentFiberReceiveMatchKind)>, RegionSetTermProjectionRejection> {
    if message.tuple_arity()? != Some(3) {
        return Ok(None);
    }
    let tag = message
        .with_tuple_element(0, |tag| {
            tag.atom_registry_index()
                .and_then(dreamvm_term::atom_registry::resolve)
                .map(|entry| entry.atom_index().atom().clone())
        })?
        .flatten();
    let selected = match tag.as_ref().map(|atom| atom.as_str()) {
        Some("system") => message
            .with_tuple_element(1, |from| {
                if from.tuple_arity()? != Some(2) {
                    return Ok(false);
                }
                let pid = from
                    .with_tuple_element(0, |pid| pid.with_pid(|_| ()))?
                    .transpose()?
                    .flatten()
                    .is_some();
                let tag = from
                    .with_tuple_element(1, resident_system_reply_tag)?
                    .transpose()?
                    .unwrap_or(false);
                Ok(pid && tag)
            })?
            .transpose()?
            .unwrap_or(false),
        Some("EXIT") => message
            .with_tuple_element(1, |from| from.with_pid(|pid| parent == Some(pid)))?
            .transpose()?
            .flatten()
            .unwrap_or(false),
        _ => false,
    };
    Ok(selected.then_some((0, ResidentFiberReceiveMatchKind::Other)))
}

// Match the same reference or alias-tag forms as the owned system-envelope
// classifier. An ordinary Info fallback must never enter a suspended callback.
pub(super) fn resident_system_reply_tag(
    tag: RegionSetTermRef<'_>,
) -> Result<bool, RegionSetTermProjectionRejection> {
    if tag.with_ordinary_ref(|_| ())?.is_some() || tag.with_magic_ref(|_, _| ())?.is_some() {
        return Ok(true);
    }
    tag.with_cons(|head, tail| {
        let alias = |term: &RegionSetTermRef<'_>| {
            term.atom_registry_index()
                .and_then(dreamvm_term::atom_registry::resolve)
                .is_some_and(|entry| entry.atom_index().atom().as_str() == "alias")
        };
        if alias(&head) {
            return Ok(tail.with_ordinary_ref(|_| ())?.is_some()
                || tail.with_magic_ref(|_, _| ())?.is_some());
        }
        head.with_cons(|alias_head, reference| {
            Ok(alias(&alias_head)
                && (reference.with_ordinary_ref(|_| ())?.is_some()
                    || reference.with_magic_ref(|_, _| ())?.is_some()))
        })?
        .transpose()
        .map(|matched| matched.unwrap_or(false))
    })?
    .transpose()
    .map(|matched| matched.unwrap_or(false))
}

pub(super) fn resident_fiber_receive_match(
    message: RegionSetTermRef<'_>,
    selection: ResidentFiberReceiveSelection<'_>,
) -> Result<Option<(usize, ResidentFiberReceiveMatchKind)>, RegionSetTermProjectionRejection> {
    let refs = match selection {
        ResidentFiberReceiveSelection::Any => {
            return Ok(Some((0, ResidentFiberReceiveMatchKind::Other)));
        }
        ResidentFiberReceiveSelection::Refs(refs)
        | ResidentFiberReceiveSelection::AliasRequests(refs) => refs,
    };
    let Some(arity) = message.tuple_arity()? else {
        return Ok(None);
    };
    let reference_index = match arity {
        2 => 0,
        3.. => 1,
        _ => return Ok(None),
    };
    let watched_index = message
        .with_tuple_element(reference_index, |reference| {
            resident_mailbox_ref_ordinal(reference, refs.iter())
        })?
        .transpose()?
        .flatten();
    let Some(watched_index) = watched_index else {
        return Ok(None);
    };
    let down = arity == 5
        && message
            .with_tuple_element(0, |tag| {
                tag.atom_registry_index().is_some_and(|index| {
                    dreamvm_term::atom_registry::resolve(index)
                        .is_some_and(|entry| entry.atom_index().atom().as_str() == "DOWN")
                })
            })?
            .unwrap_or(false);
    let kind = if matches!(selection, ResidentFiberReceiveSelection::AliasRequests(_)) {
        let alias_reply = arity == 2
            && message
                .with_tuple_element(0, |tag| resident_alias_mailbox_ref_ordinal(tag, refs))?
                .transpose()?
                .flatten()
                .is_some();
        let ordinary_down_ref = arity == 5
            && message
                .with_tuple_element(1, |reference| {
                    reference.with_ordinary_ref(|candidate| {
                        refs.iter().position(|watched| watched == candidate)
                    })
                })?
                .transpose()?
                .flatten()
                .flatten()
                .is_some();
        if alias_reply {
            ResidentFiberReceiveMatchKind::Reply
        } else if down && ordinary_down_ref {
            ResidentFiberReceiveMatchKind::Down
        } else {
            ResidentFiberReceiveMatchKind::Other
        }
    } else if arity == 2 {
        ResidentFiberReceiveMatchKind::Reply
    } else if down {
        ResidentFiberReceiveMatchKind::Down
    } else {
        ResidentFiberReceiveMatchKind::Other
    };
    Ok(Some((watched_index, kind)))
}

fn resident_alias_mailbox_ref_ordinal(
    value: RegionSetTermRef<'_>,
    refs: &[DreamRef],
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    value
        .with_cons(|head, tail| {
            let alias = head.atom_registry_index().is_some_and(|index| {
                dreamvm_term::atom_registry::resolve(index)
                    .is_some_and(|entry| entry.atom_index().atom().as_str() == "alias")
            });
            if !alias {
                return Ok(None);
            }
            tail.with_ordinary_ref(|reference| refs.iter().position(|watched| watched == reference))
                .map(Option::flatten)
        })?
        .transpose()
        .map(Option::flatten)
}

pub(super) fn resident_mailbox_ref_ordinal<'refs>(
    value: RegionSetTermRef<'_>,
    refs: impl Iterator<Item = &'refs DreamRef> + Clone,
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    if let Some(index) = value
        .with_ordinary_ref(|reference| refs.clone().position(|watched| watched == reference))?
        .flatten()
    {
        return Ok(Some(index));
    }
    value
        .with_cons(|head, tail| {
            let alias = head.atom_registry_index().is_some_and(|index| {
                dreamvm_term::atom_registry::resolve(index)
                    .is_some_and(|entry| entry.atom_index().atom().as_str() == "alias")
            });
            if !alias {
                return Ok(None);
            }
            tail.with_ordinary_ref(|reference| {
                refs.clone().position(|watched| watched == reference)
            })
            .map(Option::flatten)
        })?
        .transpose()
        .map(Option::flatten)
}

pub(super) fn resident_mailbox_await_match(
    message: RegionSetTermRef<'_>,
    refs: [&DreamRef; 2],
) -> Result<Option<usize>, RegionSetTermProjectionRejection> {
    let Some(arity) = message.tuple_arity()? else {
        return Ok(None);
    };
    let reference_index = match arity {
        2 => 0,
        3.. => 1,
        _ => return Ok(None),
    };
    message
        .with_tuple_element(reference_index, |reference| {
            resident_mailbox_ref_ordinal(reference, refs.into_iter())
        })?
        .transpose()
        .map(Option::flatten)
}

impl ProcessTermContext<'_> {
    /// Keep one process heap backend borrow across related lexical term reads.
    ///
    /// The term loan lazily opens one immutable B5 source and requalifies each
    /// word as it is read. The callback cannot retain the loan and must not
    /// reenter this context; it must return before heap mutation, collection,
    /// settlement, or resident handoff.
    #[doc(hidden)]
    pub fn with_term_read_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&dreamvm_term::RegionSetTermReadLoan<'loan>) -> R,
    ) -> R {
        self.with_current_scope(|scope| scope.with_term_read_loan(visit))
    }

    /// Keep one process heap backend borrow across a bounded semantic pair
    /// advance and its nonmoving descendant-root fulfillment.
    ///
    /// The callback cannot retain the RegionSet loan or semantic root view.
    /// It must perform all related term operations through that loan rather
    /// than reentering this context.
    #[doc(hidden)]
    pub fn with_yielding_semantic_pair_loan<R>(
        &self,
        visit: impl for<'loan> FnOnce(&mut dreamvm_term::RegionSetSemanticPairLoan<'loan>) -> R,
    ) -> R {
        self.with_current_scope(|scope| scope.with_yielding_semantic_pair_loan(visit))
    }

    /// Inspect and prepare one selected classic-inet mailbox transfer step.
    ///
    /// Classification remains inside the process owner and advances unrelated
    /// entries without acquiring an owner. A matching entry detaches the
    /// application message and optional RECEIVE roles as one same-backing
    /// cohort, while the exact mailbox removal remains behind the returned
    /// allocation-complete proof.
    #[doc(hidden)]
    pub fn prepare_next_exact_resident_inet_control_message(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        source: &dyn dreamvm_resources::inet_control::SelectedPausedInetControlSource,
        identity_domain: &VmIdentityDomain,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentDetachStep<
        ResidentInetControlMailboxPreparation,
        ResidentInetControlMailboxPreparationFailure,
    > {
        use dreamvm_resources::inet_control::SelectedInetMailboxDisposition;

        let mut work_performed = 0;
        let result = (|| {
            let Some(candidate) = process
                .inbox
                .next_resident_receive_candidate()
                .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)?
            else {
                return Ok(ResidentInetControlMailboxPreparation::Empty);
            };
            let generation = candidate.generation();
            let rare_is_none = process.rare.is_none();
            let prepared = process
                .inbox
                .with_resident_fiber_receive_candidate_words(&candidate, |payload, live_trace| {
                    let mut disposition = None;
                    self.with_term_ref(payload, &mut |message| {
                        disposition = Some(source.classify_message(&message));
                    })
                    .map_err(ResidentInetControlMailboxPreparationFailure::Term)?;
                    let disposition = disposition
                        .expect("one successful inet candidate lend invokes its classifier")
                        .map_err(ResidentInetControlMailboxPreparationFailure::Projection)?;
                    if disposition == SelectedInetMailboxDisposition::Keep {
                        return Ok(None);
                    }

                    let prepared_rare = if live_trace.is_some() && rare_is_none {
                        Some(
                            PreparedReceiveRareState::try_new(identity_domain.clone())
                                .map_err(ResidentInetControlMailboxPreparationFailure::ColdState)?,
                        )
                    } else {
                        None
                    };
                    let roots = [
                        payload,
                        payload,
                        live_trace.as_ref().map_or(payload, |(label, _)| *label),
                    ];
                    let root_count = if live_trace.is_some() { 3 } else { 1 };
                    let cohort =
                        self.detach_owned_term_cohort(lease, &roots[..root_count], retirement);
                    work_performed = cohort.work_performed;
                    let cohort = cohort
                        .result
                        .map_err(ResidentInetControlMailboxPreparationFailure::Detach)?;
                    let mut roles = cohort.into_terms();
                    let message = roles
                        .next()
                        .expect("one inet forward retains its application message");
                    let trace = live_trace.map(|(_, metadata)| {
                        let event_message = roles
                            .next()
                            .expect("one traced inet forward retains its event message");
                        let label = roles
                            .next()
                            .expect("one traced inet forward retains its live label");
                        (
                            event_message,
                            crate::OwnedSeqTraceToken::new(label, metadata),
                        )
                    });
                    assert!(
                        roles.next().is_none(),
                        "an inet forward consumes every declared cohort role"
                    );
                    Ok(Some((
                        PreparedResidentInetControlForward {
                            removal: PreparedResidentReceiveRemoval {
                                generation,
                                prepared_rare,
                                live_token: trace.is_some(),
                            },
                        },
                        message,
                        trace,
                        disposition == SelectedInetMailboxDisposition::ForwardAndLatchClosed,
                    )))
                })
                .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)??;
            let Some((removal, message, trace, saw_tcp_closed)) = prepared else {
                process
                    .inbox
                    .advance_resident_receive_candidate(&candidate)
                    .map_err(ResidentInetControlMailboxPreparationFailure::Candidate)?;
                return Ok(ResidentInetControlMailboxPreparation::Advanced);
            };
            Ok(ResidentInetControlMailboxPreparation::Forward {
                removal,
                message,
                trace,
                saw_tcp_closed,
            })
        })();
        ResidentDetachStep {
            work_performed,
            result,
        }
    }

    /// Inspect and prepare one bounded selected BEAM-fiber receive step.
    ///
    /// The current mailbox word and optional live trace label remain inside
    /// this process-owned purpose terminal. A skipped candidate advances only
    /// after projection succeeds and acquires no detached owner. A match
    /// detaches the application message and any receive-trace roles as one
    /// cohort, while mailbox removal, token transition, and timer retirement
    /// remain deferred behind the returned allocation-complete proof.
    #[doc(hidden)]
    pub fn prepare_next_exact_resident_fiber_receive(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        selection: ResidentFiberReceiveSelection<'_>,
        identity_domain: &VmIdentityDomain,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentDetachStep<ResidentFiberReceivePreparation, ResidentFiberReceivePreparationFailure>
    {
        let mut work_performed = 0;
        let result = (|| {
            let Some(candidate) = process
                .inbox
                .next_resident_receive_candidate()
                .map_err(ResidentFiberReceivePreparationFailure::Candidate)?
            else {
                return Ok(ResidentFiberReceivePreparation::Empty);
            };
            let generation = candidate.generation();
            let rare_is_none = process.rare.is_none();
            let fiber_wake_timer = process.fiber_wake_timer().cloned();
            let prepared = process
                .inbox
                .with_resident_fiber_receive_candidate_words(&candidate, |payload, live_trace| {
                    let matched = match selection {
                        ResidentFiberReceiveSelection::Any => {
                            Some((0, ResidentFiberReceiveMatchKind::Other))
                        }
                        ResidentFiberReceiveSelection::Refs(_)
                        | ResidentFiberReceiveSelection::AliasRequests(_) => {
                            let mut matched = None;
                            self.with_term_ref(payload, &mut |message| {
                                matched = Some(resident_fiber_receive_match(message, selection));
                            })
                            .map_err(ResidentFiberReceivePreparationFailure::Term)?;
                            matched
                                .expect("one successful fiber candidate lend invokes its reader")
                                .map_err(ResidentFiberReceivePreparationFailure::Projection)?
                                .filter(|(_, kind)| {
                                    !matches!(
                                        selection,
                                        ResidentFiberReceiveSelection::AliasRequests(_)
                                    ) || *kind != ResidentFiberReceiveMatchKind::Other
                                })
                        }
                    };
                    let Some((watched_index, kind)) = matched else {
                        return Ok(None);
                    };

                    let prepared_rare = if live_trace.is_some() && rare_is_none {
                        Some(
                            PreparedReceiveRareState::try_new(identity_domain.clone())
                                .map_err(ResidentFiberReceivePreparationFailure::ColdState)?,
                        )
                    } else {
                        None
                    };
                    let roots = [
                        payload,
                        payload,
                        live_trace.as_ref().map_or(payload, |(label, _)| *label),
                    ];
                    let root_count = if live_trace.is_some() { 3 } else { 1 };
                    let cohort =
                        self.detach_owned_term_cohort(lease, &roots[..root_count], retirement);
                    work_performed = cohort.work_performed;
                    let cohort = cohort
                        .result
                        .map_err(ResidentFiberReceivePreparationFailure::Detach)?;
                    let mut roles = cohort.into_terms();
                    let message = roles
                        .next()
                        .expect("a fiber receive retains its application message");
                    let trace = live_trace.map(|(_, metadata)| {
                        let trace_message = roles
                            .next()
                            .expect("a traced fiber receive retains its event message");
                        let label = roles
                            .next()
                            .expect("a traced fiber receive retains its live label");
                        (
                            trace_message,
                            crate::OwnedSeqTraceToken::new(label, metadata),
                        )
                    });
                    assert!(
                        roles.next().is_none(),
                        "a fiber receive consumes every declared cohort role"
                    );
                    Ok(Some((
                        PreparedResidentFiberReceiveRemoval {
                            removal: PreparedResidentReceiveRemoval {
                                generation,
                                prepared_rare,
                                live_token: trace.is_some(),
                            },
                            fiber_wake_timer,
                        },
                        message,
                        trace,
                        watched_index,
                        kind,
                    )))
                })
                .map_err(ResidentFiberReceivePreparationFailure::Candidate)??;
            let Some((removal, message, trace, watched_index, kind)) = prepared else {
                process
                    .inbox
                    .advance_resident_receive_candidate(&candidate)
                    .map_err(ResidentFiberReceivePreparationFailure::Candidate)?;
                return Ok(ResidentFiberReceivePreparation::Advanced);
            };
            Ok(ResidentFiberReceivePreparation::Matched {
                removal,
                message,
                trace,
                watched_index,
                kind,
            })
        })();
        ResidentDetachStep {
            work_performed,
            result,
        }
    }

    /// Classify a candidate against its exact process-owned watch references.
    ///
    /// The watch loan starts after cursor selection and ends before advance or
    /// claim. Nonmatches advance only its purpose cursor; a match moves the
    /// payload into its named root and leaves a nil placeholder at the exact
    /// inbox coordinate. The trace token remains there until terminal commit.
    ///
    /// The returned scalar timeout belongs to that same scanning holder;
    /// no watch identity, message root or cleanup authority escapes the call.
    ///
    /// # Errors
    /// Returns the original stale-candidate, term-loan or projection refusal.
    #[doc(hidden)]
    pub fn prepare_next_selected_mailbox_await(
        &self,
        process: &mut Process,
        generation: core::num::NonZeroU64,
    ) -> Result<(ResidentMailboxAwaitPreparation, bool), ResidentMailboxAwaitPreparationFailure>
    {
        let candidate = process
            .next_selected_mailbox_await_candidate(generation)
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?;
        let (watched, timed_out) = process.selected_mailbox_await_scan_view(generation).ok_or(
            ResidentMailboxAwaitPreparationFailure::Candidate(
                crate::ResidentReceiveCandidateRejection::Stale,
            ),
        )?;
        let Some(candidate) = candidate else {
            return Ok((ResidentMailboxAwaitPreparation::Empty, timed_out));
        };
        let classified = process
            .inbox
            .with_resident_mailbox_await_candidate_words(&candidate, |payload, live_trace| {
                let mut matched = None;
                self.with_term_ref(payload, &mut |message| {
                    matched = Some(resident_mailbox_await_match(message, watched));
                })
                .map_err(ResidentMailboxAwaitPreparationFailure::Term)?;
                let watched_index = matched
                    .expect("one successful mailbox-await lend invokes its reader")
                    .map_err(ResidentMailboxAwaitPreparationFailure::Projection)?;
                Ok::<_, ResidentMailboxAwaitPreparationFailure>((
                    watched_index,
                    live_trace.is_some(),
                ))
            })
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)??;
        let (Some(watched_index), live_token) = classified else {
            process
                .advance_selected_mailbox_await_candidate(generation, &candidate)
                .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?;
            return Ok((ResidentMailboxAwaitPreparation::Advanced, timed_out));
        };
        process
            .claim_selected_mailbox_await_candidate(generation, candidate, live_token)
            .map_err(ResidentMailboxAwaitPreparationFailure::Candidate)?;
        Ok((
            ResidentMailboxAwaitPreparation::Matched { watched_index },
            timed_out,
        ))
    }

    /// Lend the exact matched-message root through one lexical owner borrow.
    /// The callback cannot retain the resident view or any nested projection.
    #[doc(hidden)]
    pub fn with_selected_mailbox_await_message<R>(
        &self,
        process: &Process,
        generation: core::num::NonZeroU64,
        read: impl for<'term> FnOnce(RegionSetTermRef<'term>) -> R,
    ) -> Result<R, ResidentMailboxAwaitProjectionFailure> {
        let word = process
            .selected_mailbox_await_message_word(generation)
            .ok_or(ResidentMailboxAwaitProjectionFailure::State)?;
        let mut read = Some(read);
        let mut output = None;
        self.with_term_ref(word, &mut |message| {
            output =
                Some(read.take().expect(
                    "the mailbox-await lender invokes one lexical callback",
                )(message));
        })
        .map_err(ResidentMailboxAwaitProjectionFailure::Term)?;
        Ok(output.expect("one successful mailbox-await lend invokes its callback"))
    }

    /// Prepare the sole receive-trace source for one matched mailbox await.
    ///
    /// A live token detaches the process-owned message root and its private
    /// inbox label as one immutable cohort. The message stays in its named
    /// process root and the token stays behind the exact removal proof until
    /// terminal commit. Successful preparation, including the no-trace case,
    /// closes this one-shot boundary so destination retries retain the
    /// returned owners instead of reprojecting or replaying the event.
    #[doc(hidden)]
    pub fn prepare_selected_mailbox_await_receive_trace(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        generation: core::num::NonZeroU64,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentDetachStep<
        Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        ResidentMailboxAwaitReceiveTracePreparationFailure,
    > {
        let mut work_performed = 0;
        let result = (|| {
            let trace = process
                .with_selected_mailbox_await_receive_trace_words(
                    generation,
                    |message, live_trace| {
                        let Some((label, metadata)) = live_trace else {
                            return Ok(None);
                        };
                        let cohort =
                            self.detach_owned_term_cohort(lease, &[message, label], retirement);
                        work_performed = cohort.work_performed;
                        let cohort = cohort
                            .result
                            .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Detach)?;
                        let mut roles = cohort.into_terms();
                        let message = roles
                            .next()
                            .expect("a mailbox-await trace cohort retains its message");
                        let label = roles
                            .next()
                            .expect("a mailbox-await trace cohort retains its live label");
                        assert!(
                            roles.next().is_none(),
                            "a mailbox-await trace cohort consumes every declared role"
                        );
                        Ok(Some((
                            message,
                            crate::OwnedSeqTraceToken::new(label, metadata),
                        )))
                    },
                )
                .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate)??;
            process
                .mark_selected_mailbox_await_receive_trace_prepared(generation)
                .map_err(ResidentMailboxAwaitReceiveTracePreparationFailure::Candidate)?;
            Ok(trace)
        })();
        ResidentDetachStep {
            work_performed,
            result,
        }
    }

    /// Detach every role required by one selected ordinary send exactly once.
    ///
    /// The message root is deliberately repeated for payload publication,
    /// each ordinary trace route, and the sequential trace event. A live token
    /// similarly repeats its label for payload propagation and event shaping.
    /// The GC cohort detach preserves aliases and one immutable backing across
    /// those purpose roles. The sender's sequential clock commits only after
    /// every role and retained carrier has formed successfully.
    #[doc(hidden)]
    #[allow(
        clippy::too_many_arguments,
        reason = "message, trace and copy-purpose roles join one source transaction"
    )]
    pub fn start_exact_resident_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
        authored_trace_target: Option<ResidentSendAuthoredTargetSource>,
        observe_local_copy: bool,
    ) -> Result<ResidentSendSourceDetachSession, ResidentSendSourcePreparationFailure> {
        let include_seq_trace = seq_trace_effect.advances();
        let sequential_roles = if include_seq_trace { 3 } else { 0 };
        let authored_trace_target_count = if authored_trace_target.is_some() {
            ordinary_trace_count
        } else {
            0
        };
        let max_roles = ordinary_trace_count
            .checked_add(1)
            .and_then(|count| count.checked_add(sequential_roles))
            .and_then(|count| count.checked_add(authored_trace_target_count))
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(max_roles)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let ordinary_trace_messages = Vec::new();
        let mut ordinary_trace_messages = ordinary_trace_messages;
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let mut authored_trace_targets = Vec::new();
        authored_trace_targets
            .try_reserve_exact(authored_trace_target_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let prepared_token = include_seq_trace
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        roots.push(message);
        if let Some(prepared) = &prepared_token {
            roots.push(prepared.fanout_parts().0);
        }
        roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
        if let Some(prepared) = &prepared_token {
            roots.push(message);
            roots.push(prepared.fanout_parts().0);
        }
        if let Some(target) = authored_trace_target {
            roots.extend(std::iter::repeat_n(
                target.word,
                authored_trace_target_count,
            ));
        }
        let mut copy_seat = Vec::new();
        if observe_local_copy {
            copy_seat
                .try_reserve_exact(1)
                .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        }
        let detach = if observe_local_copy {
            let mut copy_roles = Vec::new();
            copy_roles
                .try_reserve_exact(roots.len())
                .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
            copy_roles.push(dreamvm_term::SelectedSendCopyRole::PayloadLitopt);
            if prepared_token.is_some() {
                copy_roles.push(dreamvm_term::SelectedSendCopyRole::Ordinary);
            }
            copy_roles.resize(roots.len(), dreamvm_term::SelectedSendCopyRole::Ignore);
            self.start_selected_send_cohort_detach(lease, roots, copy_roles)
        } else {
            self.start_owned_term_cohort_detach(lease, roots)
        }
        .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        Ok(ResidentSendSourceDetachSession {
            detach: Some(detach),
            copy_seat,
            payload: ResidentSendDetachPayload::Resident,
            prepared_token,
            defer_token_commit: observe_local_copy,
            native_local_copy: false,
            native_acceptance: None,
            native_token_accepted: false,
            native_copy_settled: false,
            native_label_failed: false,
            native_owned: None,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count,
            authored_trace_targets,
        })
    }

    /// Detach every role required by one selected port send exactly once.
    ///
    /// A command's lexical message has shape `{Sender, {command, Data}}`, and
    /// only `Data` enters that port effect. Close, connect, and bad-signal
    /// operations have no command-data role. The whole lexical message is
    /// repeated for its optional send/2 return, every ordinary trace route,
    /// and the single sequential SEND event. No delivery token is attached to
    /// a port operation.
    #[doc(hidden)]
    // Keep the exact semantic coordinates and rooted roles in one admission call.
    #[allow(clippy::too_many_arguments)]
    pub fn start_exact_resident_port_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        project_command_data: bool,
        include_message_return: bool,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
    ) -> Result<ResidentSendSourceDetachSession, ResidentSendSourcePreparationFailure> {
        let command_data = if project_command_data {
            let mut command = self.nil();
            if !self
                .project_tuple_element_into(message, 1, &mut command)
                .map_err(ResidentSendSourcePreparationFailure::Projection)?
            {
                return Err(ResidentSendSourcePreparationFailure::ShapeChanged);
            }
            let mut data = self.nil();
            if !self
                .project_tuple_element_into(command, 1, &mut data)
                .map_err(ResidentSendSourcePreparationFailure::Projection)?
            {
                return Err(ResidentSendSourcePreparationFailure::ShapeChanged);
            }
            Some(data)
        } else {
            None
        };

        let prepared_token = seq_trace_effect
            .advances()
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        let sequential_roles = if prepared_token.is_some() { 2 } else { 0 };
        let role_count = ordinary_trace_count
            .checked_add(usize::from(project_command_data))
            .and_then(|count| count.checked_add(usize::from(include_message_return)))
            .and_then(|count| count.checked_add(sequential_roles))
            .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(role_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        let mut ordinary_trace_messages = Vec::new();
        ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;

        if let Some(data) = command_data {
            roots.push(data);
        }
        if include_message_return {
            roots.push(message);
        }
        roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
        if let Some(prepared) = &prepared_token {
            roots.push(message);
            roots.push(prepared.fanout_parts().0);
        }
        debug_assert_eq!(roots.len(), role_count);
        let detach = self
            .start_owned_term_cohort_detach(lease, roots)
            .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        Ok(ResidentSendSourceDetachSession {
            detach: Some(detach),
            copy_seat: Vec::new(),
            payload: ResidentSendDetachPayload::Port {
                project_command_data,
                include_message_return,
            },
            prepared_token,
            defer_token_commit: false,
            native_local_copy: false,
            native_acceptance: None,
            native_token_accepted: false,
            native_copy_settled: false,
            native_label_failed: false,
            native_owned: None,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count: 0,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Start one bounded selected send from an already-owned payload.
    ///
    /// Only the running sender's sequential-trace label remains resident. The
    /// application payload stays move-only inside the returned transaction,
    /// and its immutable clones are minted only after every resident label
    /// role is ready. A tokenless send therefore needs no lower resident
    /// detach while retaining the same one-shot publication terminal.
    #[doc(hidden)]
    pub fn start_owned_resident_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
    ) -> Result<ResidentSendSourceDetachSession, ResidentOwnedSendSourcePreparationFailure> {
        self.start_owned_resident_send_source_detach_for_copy(
            process,
            lease,
            source,
            ordinary_trace_count,
            seq_trace_effect,
            false,
        )
    }

    /// Start a native local send with its original token retained through lookup.
    #[doc(hidden)]
    pub fn start_selected_owned_resident_send_source_detach(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
    ) -> Result<ResidentSendSourceDetachSession, ResidentOwnedSendSourcePreparationFailure> {
        self.start_owned_resident_send_source_detach_for_copy(
            process,
            lease,
            source,
            ordinary_trace_count,
            seq_trace_effect,
            true,
        )
    }

    fn start_owned_resident_send_source_detach_for_copy(
        &self,
        process: &Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
        seq_trace_effect: ResidentSendSeqTraceEffect,
        native_local_copy: bool,
    ) -> Result<ResidentSendSourceDetachSession, ResidentOwnedSendSourcePreparationFailure> {
        let fail = |source, failure| ResidentOwnedSendSourcePreparationFailure { source, failure };
        let mut copy_seat = Vec::new();
        if native_local_copy && copy_seat.try_reserve_exact(1).is_err() {
            return Err(fail(source, ResidentSendSourcePreparationFailure::Storage));
        }
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return Err(fail(source, ResidentSendSourcePreparationFailure::Storage));
        }
        let prepared_token = seq_trace_effect
            .advances()
            .then(|| process.prepare_resident_seq_trace_for_bounded_send())
            .flatten();
        let detach = if let Some(prepared) = &prepared_token {
            let label = prepared.fanout_parts().0;
            let roots = vec![label, label];
            match self.start_owned_term_cohort_detach(lease, roots) {
                Ok(detach) => Some(detach),
                Err(failure) => {
                    return Err(fail(
                        source,
                        ResidentSendSourcePreparationFailure::Detach(failure),
                    ));
                }
            }
        } else {
            None
        };
        Ok(ResidentSendSourceDetachSession {
            detach,
            copy_seat,
            payload: ResidentSendDetachPayload::Owned(source),
            prepared_token,
            defer_token_commit: native_local_copy,
            native_local_copy,
            native_acceptance: None,
            native_token_accepted: false,
            native_copy_settled: false,
            native_label_failed: false,
            native_owned: None,
            ordinary_trace_messages,
            ordinary_trace_count,
            authored_trace_target_count: 0,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Restart a failed native label traversal from its rewritten original root.
    /// The returned partial traversal must retire after the resident lease.
    #[doc(hidden)]
    pub fn restart_native_send_label_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
    ) -> Result<
        dreamvm_gc::ProcessOwnedTermCohortDetachCancellation,
        ResidentSendSourcePreparationFailure,
    > {
        assert!(session.native_label_failed);
        let label = session
            .prepared_token
            .as_ref()
            .expect("the failed native label remains rooted")
            .fanout_parts()
            .0;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(2)
            .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
        roots.push(label);
        roots.push(label);
        let replacement = self
            .start_owned_term_cohort_detach(lease, roots)
            .map_err(ResidentSendSourcePreparationFailure::Detach)?;
        let previous = session
            .detach
            .replace(replacement)
            .expect("the failed native detach remains installed");
        session.native_label_failed = false;
        Ok(previous.into_cancellation())
    }

    /// Advance a bounded send detach turn under the same source loan.
    #[doc(hidden)]
    pub fn advance_exact_resident_send_source_detach(
        &self,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
        budget: usize,
    ) -> ResidentSendSourceDetachStep {
        let Some(detach) = &mut session.detach else {
            return ResidentSendSourceDetachStep {
                work_performed: 0,
                result: Ok(ResidentSendSourceDetachProgress::Ready),
            };
        };
        let step = self.advance_owned_term_cohort_detach_with_budget(lease, detach, budget);
        ResidentSendSourceDetachStep {
            work_performed: step.work_performed,
            result: step
                .result
                .map(|progress| match progress {
                    dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending => {
                        ResidentSendSourceDetachProgress::Pending
                    }
                    dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready => {
                        ResidentSendSourceDetachProgress::Ready
                    }
                })
                .map_err(ResidentSendSourcePreparationFailure::Detach),
        }
    }

    /// Publish a ready bounded source cohort and then commit its send token.
    #[doc(hidden)]
    pub fn finish_exact_resident_send_source_detach(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        session: &mut ResidentSendSourceDetachSession,
    ) -> ResidentSendSourceDetachStep<ResidentSendSources> {
        let mut work_performed = 0;
        let cohort = match session.detach.as_mut() {
            Some(detach) => {
                let finish = self.finish_owned_term_cohort_detach(lease, detach);
                work_performed = finish.work_performed;
                match finish.result {
                    Ok(cohort) => Some(cohort),
                    Err(error) => {
                        return ResidentSendSourceDetachStep {
                            work_performed,
                            result: Err(ResidentSendSourcePreparationFailure::Detach(error)),
                        };
                    }
                }
            }
            None => None,
        };

        // Pin refusal leaves the original transaction untouched. Once pinning
        // succeeds, the lower session has no remaining publication owner and
        // the already prepared role vectors can move into the terminal result.
        let mut copy_observation = std::mem::take(&mut session.copy_seat);
        if let Some(observation) = session.detach.as_mut().and_then(
            dreamvm_gc::ProcessOwnedTermCohortDetachSession::take_selected_send_copy_observation,
        ) {
            copy_observation.push(observation);
        }
        drop(session.detach.take());
        let payload = std::mem::replace(&mut session.payload, ResidentSendDetachPayload::Resident);
        let prepared_token = if session.defer_token_commit {
            None
        } else {
            session.prepared_token.take()
        };
        let mut ordinary_trace_messages = std::mem::take(&mut session.ordinary_trace_messages);
        let ordinary_trace_count = std::mem::replace(&mut session.ordinary_trace_count, 0);
        let authored_trace_target_count =
            std::mem::replace(&mut session.authored_trace_target_count, 0);
        let mut authored_trace_targets = std::mem::take(&mut session.authored_trace_targets);
        let token_parts = prepared_token
            .as_ref()
            .or(session.prepared_token.as_ref())
            .map(crate::process::PreparedResidentSeqTraceSend::fanout_parts);
        let result = (|| {
            let mut roles = cohort.map(OwnedTermCohort::into_terms);
            if let ResidentSendDetachPayload::Port {
                project_command_data,
                include_message_return,
            } = &payload
            {
                let command_data = project_command_data.then(|| {
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one port command retains its command-data role")
                });
                let port_return_message = (*include_message_return).then(|| {
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one returning port send retains its lexical message")
                });
                for _ in 0..ordinary_trace_count {
                    ordinary_trace_messages.push(
                        roles
                            .as_mut()
                            .and_then(Iterator::next)
                            .expect("one port send retains every ordinary trace role"),
                    );
                }
                let seq_trace_event = token_parts.map(|(_, metadata)| {
                    let message = roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one port send retains its sequential event message");
                    let label = roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one port send retains its sequential event label");
                    (message, crate::OwnedSeqTraceToken::new(label, metadata))
                });
                assert_eq!(
                    authored_trace_target_count, 0,
                    "a port send has no resident authored target source"
                );
                assert!(
                    authored_trace_targets.is_empty(),
                    "a port send has no detached authored target"
                );
                assert!(
                    roles.as_mut().is_none_or(|roles| roles.next().is_none()),
                    "one port send consumes every declared source role"
                );
                if let Some(prepared_token) = prepared_token {
                    process.commit_resident_seq_trace_for_bounded_send(prepared_token);
                }
                return Ok(ResidentSendSources {
                    copy_observation: Vec::new(),
                    payload: ResidentSendFinishedPayload::Port(command_data),
                    port_return_message,
                    ordinary_trace_messages,
                    seq_trace_event,
                    authored_trace_targets,
                });
            }
            let resident_payload = matches!(&payload, ResidentSendDetachPayload::Resident);
            let payload_message = match payload {
                ResidentSendDetachPayload::Resident => roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one resident send retains its payload role"),
                ResidentSendDetachPayload::Owned(source) => source,
                ResidentSendDetachPayload::Port { .. } => {
                    unreachable!("the port-send source returned through its purpose terminal")
                }
            };
            let delivery_token = token_parts.as_ref().map(|(_, metadata)| {
                let label = roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one bounded send retains its delivery label role");
                crate::OwnedSeqTraceToken::new(label, metadata.clone())
            });
            if resident_payload {
                for _ in 0..ordinary_trace_count {
                    ordinary_trace_messages.push(
                        roles
                            .as_mut()
                            .and_then(Iterator::next)
                            .expect("one resident send retains every ordinary trace role"),
                    );
                }
            } else {
                ordinary_trace_messages
                    .extend(std::iter::repeat_n(&payload_message, ordinary_trace_count).cloned());
            }
            let seq_trace_event = token_parts.map(|(_, metadata)| {
                let message = if resident_payload {
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("one resident send retains its sequential event message")
                } else {
                    payload_message.clone()
                };
                let label = roles
                    .as_mut()
                    .and_then(Iterator::next)
                    .expect("one bounded send retains its sequential event label");
                (message, crate::OwnedSeqTraceToken::new(label, metadata))
            });
            for _ in 0..authored_trace_target_count {
                authored_trace_targets.push(
                    roles
                        .as_mut()
                        .and_then(Iterator::next)
                        .expect("each authored send trace retains its exact target role"),
                );
            }
            assert!(
                roles.as_mut().is_none_or(|roles| roles.next().is_none()),
                "one bounded send consumes every declared source role"
            );
            if let Some(prepared_token) = prepared_token {
                process.commit_resident_seq_trace_for_bounded_send(prepared_token);
            }
            Ok(ResidentSendSources {
                copy_observation,
                payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                    payload_message,
                    delivery_token,
                )),
                port_return_message: None,
                ordinary_trace_messages,
                seq_trace_event,
                authored_trace_targets,
            })
        })();
        ResidentSendSourceDetachStep {
            work_performed,
            result,
        }
    }

    /// Detach a runtime-NIF payload and its ordinary trace roles.
    ///
    /// OTP's `enif_send` path participates in ordinary process tracing but
    /// does not emit a sequential SEND event or advance the caller's
    /// sequential trace token. The complete resident cohort is still detached
    /// once so payload and trace roles preserve aliases and immutable backing.
    #[doc(hidden)]
    pub fn prepare_exact_resident_nif_send_sources(
        &self,
        lease: &SchedulerTermLease,
        message: ExecutionWord,
        ordinary_trace_count: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentSendSourceDetachStep<ResidentSendSources> {
        let mut work_performed = 0;
        let result = (|| {
            let root_count = ordinary_trace_count
                .checked_add(1)
                .ok_or(ResidentSendSourcePreparationFailure::Storage)?;
            let mut roots = Vec::new();
            roots
                .try_reserve_exact(root_count)
                .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
            if roots.capacity() != root_count {
                return Err(ResidentSendSourcePreparationFailure::Storage);
            }
            let mut ordinary_trace_messages = Vec::new();
            ordinary_trace_messages
                .try_reserve_exact(ordinary_trace_count)
                .map_err(|_| ResidentSendSourcePreparationFailure::Storage)?;
            if ordinary_trace_messages.capacity() != ordinary_trace_count {
                return Err(ResidentSendSourcePreparationFailure::Storage);
            }
            roots.push(message);
            roots.extend(std::iter::repeat_n(message, ordinary_trace_count));
            let cohort = self.detach_owned_term_cohort(lease, &roots, retirement);
            work_performed = cohort.work_performed;
            let cohort = cohort
                .result
                .map_err(ResidentSendSourcePreparationFailure::Detach)?;
            let mut roles = cohort.into_terms();
            let payload = roles
                .next()
                .expect("one runtime NIF send retains its payload role");
            ordinary_trace_messages.extend(roles.by_ref());
            assert_eq!(
                ordinary_trace_messages.len(),
                ordinary_trace_count,
                "one runtime NIF send consumes every declared ordinary trace role"
            );
            Ok(ResidentSendSources {
                copy_observation: Vec::new(),
                payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                    payload, None,
                )),
                port_return_message: None,
                ordinary_trace_messages,
                seq_trace_event: None,
                authored_trace_targets: Vec::new(),
            })
        })();
        ResidentSendSourceDetachStep {
            work_performed,
            result,
        }
    }

    /// Prepare one already-owned native payload for the shared send terminal.
    ///
    /// The application source remains the canonical selected [`OwnedTerm`].
    /// Immutable owner clones name the payload, ordinary trace, and sequential
    /// trace roles. Only the process-owned sequential label is detached under
    /// the current lease. Any rejection returns the exact caller source and
    /// leaves the sender token and clock unchanged.
    #[doc(hidden)]
    pub fn prepare_owned_resident_send_sources(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        source: OwnedTerm,
        ordinary_trace_count: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentSendSourceDetachStep<ResidentSendSources, ResidentOwnedSendSourcePreparationFailure>
    {
        let fail = |source, failure| ResidentOwnedSendSourcePreparationFailure { source, failure };
        let mut work_performed = 0;
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return ResidentSendSourceDetachStep {
                work_performed,
                result: Err(fail(source, ResidentSendSourcePreparationFailure::Storage)),
            };
        }
        let result = process.with_prepared_resident_seq_trace_for_send(|token| {
            let labels = if let Some(token) = token {
                let labels =
                    self.detach_owned_term_cohort(lease, &[token.label, token.label], retirement);
                work_performed = labels.work_performed;
                match labels.result {
                    Ok(labels) => Some(labels),
                    Err(failure) => {
                        return Err(fail(
                            source,
                            ResidentSendSourcePreparationFailure::Detach(failure),
                        ));
                    }
                }
            } else {
                None
            };

            ordinary_trace_messages
                .extend(std::iter::repeat_n(&source, ordinary_trace_count).cloned());
            let (delivery_token, seq_trace_event) = match (token, labels) {
                (None, None) => (None, None),
                (Some(token), Some(labels)) => {
                    let mut labels = labels.into_terms();
                    let delivery_label = labels
                        .next()
                        .expect("one native send retains its delivery label");
                    let event_label = labels
                        .next()
                        .expect("one native send retains its sequential event label");
                    assert!(labels.next().is_none());
                    (
                        Some(crate::OwnedSeqTraceToken::new(
                            delivery_label,
                            token.metadata.clone(),
                        )),
                        Some((
                            source.clone(),
                            crate::OwnedSeqTraceToken::new(event_label, token.metadata.clone()),
                        )),
                    )
                }
                _ => unreachable!("one live send token detaches exactly two label roles"),
            };
            Ok(ResidentSendSources {
                copy_observation: Vec::new(),
                payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                    source,
                    delivery_token,
                )),
                port_return_message: None,
                ordinary_trace_messages: std::mem::take(&mut ordinary_trace_messages),
                seq_trace_event,
                authored_trace_targets: Vec::new(),
            })
        });
        ResidentSendSourceDetachStep {
            work_performed,
            result,
        }
    }

    /// Prepare an already-owned Rustler NIF payload without sequential trace.
    ///
    /// ERTS's null-message-environment send attaches `undefined` to the
    /// delivery and does not advance or emit the caller's sequential token.
    /// Immutable owner clones supply the ordinary trace roles while retaining
    /// exact aliasing with the payload.
    #[doc(hidden)]
    pub fn prepare_owned_resident_nif_send_sources(
        &self,
        source: OwnedTerm,
        ordinary_trace_count: usize,
    ) -> Result<ResidentSendSources, ResidentOwnedSendSourcePreparationFailure> {
        let mut ordinary_trace_messages = Vec::new();
        if ordinary_trace_messages
            .try_reserve_exact(ordinary_trace_count)
            .is_err()
        {
            return Err(ResidentOwnedSendSourcePreparationFailure {
                source,
                failure: ResidentSendSourcePreparationFailure::Storage,
            });
        }
        ordinary_trace_messages.extend(std::iter::repeat_n(&source, ordinary_trace_count).cloned());
        Ok(ResidentSendSources {
            copy_observation: Vec::new(),
            payload: ResidentSendFinishedPayload::Process(ResidentOwnedSendPayload::new(
                source, None,
            )),
            port_return_message: None,
            ordinary_trace_messages,
            seq_trace_event: None,
            authored_trace_targets: Vec::new(),
        })
    }

    /// Prepare and detach one exact receive source under one running inventory.
    ///
    /// The purpose terminal is called only by the scheduler's sealed
    /// `RunningRootInventory` projection. The opaque candidate selects the
    /// inventoried mailbox word directly; no mutable interpreter destination
    /// is consulted. Payload and label words remain inside this process-owned
    /// operation; only detached owners and the rootless removal proof return.
    #[doc(hidden)]
    pub fn prepare_exact_resident_receive_removal(
        &self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        candidate: &crate::ResidentReceiveCandidate,
        identity_domain: &VmIdentityDomain,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentDetachStep<
        (
            PreparedResidentReceiveRemoval,
            Option<(OwnedTerm, crate::OwnedSeqTraceToken)>,
        ),
        ResidentReceiveRemovalPreparationFailure,
    > {
        let generation = candidate.generation();
        let rare_is_none = process.rare.is_none();
        let mut work_performed = 0;
        let result = process
            .inbox
            .with_resident_receive_candidate_words(candidate, |payload, live_trace| {
                let prepared_rare = if live_trace.is_some() && rare_is_none {
                    Some(
                        PreparedReceiveRareState::try_new(identity_domain.clone())
                            .map_err(ResidentReceiveRemovalPreparationFailure::ColdState)?,
                    )
                } else {
                    None
                };
                let trace = match live_trace {
                    None => None,
                    Some((label, metadata)) => {
                        let cohort =
                            self.detach_owned_term_cohort(lease, &[payload, label], retirement);
                        work_performed = cohort.work_performed;
                        let cohort = cohort
                            .result
                            .map_err(ResidentReceiveRemovalPreparationFailure::Detach)?;
                        let mut roles = cohort.into_terms();
                        let message = roles
                            .next()
                            .expect("a selected receive cohort retains its message");
                        let label = roles
                            .next()
                            .expect("a selected receive cohort retains its live label");
                        assert!(
                            roles.next().is_none(),
                            "a selected receive cohort consumes every declared role"
                        );
                        Some((message, crate::OwnedSeqTraceToken::new(label, metadata)))
                    }
                };
                Ok((
                    if trace.is_none() {
                        PreparedResidentReceiveRemoval::tokenless(generation)
                    } else {
                        PreparedResidentReceiveRemoval {
                            generation,
                            prepared_rare,
                            live_token: true,
                        }
                    },
                    trace,
                ))
            })
            .map_err(|_| ResidentReceiveRemovalPreparationFailure::StaleCandidate)
            .and_then(core::convert::identity);
        ResidentDetachStep {
            work_performed,
            result,
        }
    }
}

impl ResidentNativeMailboxTermScope<'_, '_> {
    /// Detach the current message and optional live label as one exact cohort.
    #[doc(hidden)]
    pub fn take(
        self,
        process: &mut Process,
        lease: &SchedulerTermLease,
        _identity_domain: &VmIdentityDomain,
        budget: usize,
        retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
    ) -> ResidentNativeMailboxTakeOutcome<Option<(OwnedTerm, Option<crate::OwnedSeqTraceToken>)>>
    {
        if retirement.is_some() {
            return ResidentNativeMailboxTakeOutcome {
                work_performed: 0,
                result: Err(ResidentNativeMailboxTakeFailure::Pending),
            };
        }
        if self.request_cleanup {
            let reference = self
                .request_ref
                .as_ref()
                .expect("request cleanup retains its exact request reference");
            return self
                .heap
                .take_native_request_cleanup_matching_owned_with_kind(
                    process,
                    lease,
                    std::slice::from_ref(reference),
                    budget,
                    retirement,
                )
                .map(|matched| matched.map(|(message, _, _, token)| (message, token)));
        }
        let taken = if let Some(reference) = self.request_ref.as_ref() {
            take_native_mailbox_message_owned_from(
                process,
                self.heap,
                lease,
                NativeMailboxTakeMode::AliasRequest(std::slice::from_ref(reference)),
                budget,
                retirement,
            )
        } else {
            take_native_mailbox_message_owned_from(
                process,
                self.heap,
                lease,
                self.purpose,
                budget,
                retirement,
            )
        };
        taken.map(|taken| match taken {
            Some(NativeMailboxTaken::Message(message, token, _, kind)) => {
                let NativeMailboxOutput::Message(output) = self.output else {
                    unreachable!("message purpose retains its message output")
                };
                if let Some(output) = output {
                    *output = kind;
                }
                Some((message, token))
            }
            Some(NativeMailboxTaken::Metadata(metadata)) => {
                let NativeMailboxOutput::Metadata(output) = self.output else {
                    unreachable!("metadata purpose retains its original response borrow")
                };
                *output = Some(metadata);
                None
            }
            None => None,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) enum NativeMailboxTakeMode<'refs> {
    Any,
    Service,
    System,
    Metadata,
    AliasRequest(&'refs [DreamRef]),
    AliasRequestCleanup(&'refs [DreamRef]),
    Refs { refs: &'refs [DreamRef] },
}

enum NativeMailboxPayload {
    Inline(OwnedTerm),
    Detach(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
}

fn prepare_native_mailbox_payload(
    heap: &ProcessTermContext<'_>,
    lease: &SchedulerTermLease,
    roots: &[ExecutionWord],
    budget: usize,
) -> Result<NativeMailboxPayload, ResidentNativeMailboxTakeFailure> {
    use dreamvm_gc::ProcessOwnedTermCohortDetachFailure as Failure;
    use dreamvm_term::DecodedExecutionWord;
    if budget > 0 && roots.len() == 1 {
        let root = roots[0];
        let scalar = dreamvm_term::execution_word_proof().classify_public(root);
        if let Ok(
            scalar @ (DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::EmptyTuple),
        ) = scalar
        {
            let owned = heap
                .with_current_scope(|scope| {
                    scope.with_term_ref(root, |term| match scalar {
                        DecodedExecutionWord::Small(value) => OwnedTerm::portable_small(value)
                            .map_err(|rejection| Failure::PortableImmediate {
                                index: 0,
                                rejection,
                            }),
                        DecodedExecutionWord::Atom(_) => term
                            .as_atom()
                            .map_err(|rejection| Failure::Projection {
                                index: 0,
                                rejection,
                            })
                            .map(|atom| {
                                OwnedTerm::portable_atom(
                                    atom.expect("a qualified atom retains its canonical identity"),
                                )
                            }),
                        DecodedExecutionWord::Nil => Ok(OwnedTerm::portable_nil()),
                        DecodedExecutionWord::EmptyTuple => Ok(OwnedTerm::portable_empty_tuple()),
                        _ => unreachable!("only inline portable scalars enter this projection"),
                    })
                })
                .map_err(|rejection| {
                    ResidentNativeMailboxTakeFailure::Detach(Failure::Source {
                        index: 0,
                        rejection,
                    })
                })?
                .map_err(ResidentNativeMailboxTakeFailure::Detach)?;
            return Ok(NativeMailboxPayload::Inline(owned));
        }
    }
    heap.start_owned_term_cohort_detach(lease, roots.to_vec())
        .map(NativeMailboxPayload::Detach)
        .map_err(ResidentNativeMailboxTakeFailure::Detach)
}

#[allow(
    clippy::type_complexity,
    reason = "the detached payload retains its optional sequence token and exact receive match metadata"
)]
pub(super) fn take_native_mailbox_message_owned_from(
    process: &mut Process,
    heap: &ProcessTermContext<'_>,
    lease: &SchedulerTermLease,
    mode: NativeMailboxTakeMode<'_>,
    budget: usize,
    retirement: &mut Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
) -> ResidentNativeMailboxTakeOutcome<Option<NativeMailboxTaken>> {
    let mut work_performed = 0usize;
    if retirement.is_some() {
        return ResidentNativeMailboxTakeOutcome {
            work_performed,
            result: Err(ResidentNativeMailboxTakeFailure::Pending),
        };
    }
    let result = (|| -> Result<Option<NativeMailboxTaken>, ResidentNativeMailboxTakeFailure> {
        let (request, mut session) = match process.resident_native_mailbox_detach_request() {
            Some(request) => {
                let matching_mode =
                    process.with_resident_native_mailbox_detach_mut(request, |session| {
                        matches!(
                            (&session.candidate, mode),
                            (
                                ResidentNativeMailboxCandidate::Metadata { .. },
                                NativeMailboxTakeMode::Metadata
                            ) | (
                                ResidentNativeMailboxCandidate::Any(..),
                                NativeMailboxTakeMode::Any | NativeMailboxTakeMode::Service
                            ) | (
                                ResidentNativeMailboxCandidate::Refs(..),
                                NativeMailboxTakeMode::AliasRequest(..)
                                    | NativeMailboxTakeMode::AliasRequestCleanup(..)
                                    | NativeMailboxTakeMode::Refs { .. }
                                    | NativeMailboxTakeMode::System
                            )
                        )
                    })?;
                if !matching_mode {
                    return Err(ResidentNativeMailboxTakeFailure::SlotOccupied);
                }
                (
                    Some(request),
                    process.take_resident_native_mailbox_detach(request)?,
                )
            }
            None => {
                let (candidate, detach, live_token) = match mode {
                    NativeMailboxTakeMode::Metadata => {
                        let Some(dictionary) = process
                            .native_process_dictionary()
                            .filter(|dictionary| !dictionary.is_empty())
                        else {
                            return Ok(Some(NativeMailboxTaken::Metadata(
                                ResidentNativeSysMetadata {
                                    parent: process.parent.clone(),
                                    dictionary_roles: Vec::new(),
                                },
                            )));
                        };
                        let mut roots = Vec::new();
                        roots
                            .try_reserve_exact(
                                dictionary
                                    .len()
                                    .checked_mul(2)
                                    .expect("a resident dictionary extent fits its root inventory"),
                            )
                            .map_err(ResidentNativeMailboxTakeFailure::ColdState)?;
                        heap.with_current_scope(|scope| {
                            scope.visit_process_dictionary_pairs(dictionary, |_, key, value| {
                                roots.extend([key, value]);
                                work_performed = work_performed
                                    .checked_add(2)
                                    .expect("dictionary root selection work fits usize");
                                Ok::<_, core::convert::Infallible>(())
                            })
                        })
                        .map_err(|_| ResidentNativeMailboxTakeFailure::Dictionary)?;
                        let detach = heap
                            .start_owned_term_cohort_detach(lease, roots)
                            .map_err(ResidentNativeMailboxTakeFailure::Detach)?;
                        (
                            ResidentNativeMailboxCandidate::Metadata {
                                parent: process.parent.clone(),
                            },
                            NativeMailboxPayload::Detach(detach),
                            false,
                        )
                    }
                    NativeMailboxTakeMode::Any | NativeMailboxTakeMode::Service => {
                        let parent = process.parent.as_ref();
                        let candidate = process
                            .inbox
                            .next_resident_receive_candidate()
                            .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)?;
                        let Some(candidate) = candidate else {
                            return Ok(None);
                        };
                        let (detach, live_token, message_kind) = process
                            .inbox
                            .with_resident_fiber_receive_candidate_words(
                                &candidate,
                                |payload, live_trace| {
                                    let mut message_kind = Ok(ResidentNativeMessageKind::Message);
                                    if matches!(mode, NativeMailboxTakeMode::Service) {
                                        heap.with_term_ref(payload, &mut |message| {
                                            message_kind =
                                                resident_parent_exit_kind(&message, parent);
                                        })
                                        .map_err(ResidentNativeMailboxTakeFailure::Term)?;
                                    }
                                    let message_kind = message_kind
                                        .map_err(ResidentNativeMailboxTakeFailure::Projection)?;
                                    let live_token = live_trace.is_some();
                                    let roots =
                                        [payload, live_trace.map_or(payload, |(label, _)| label)];
                                    let root_count = 1 + usize::from(live_token);
                                    work_performed = work_performed
                                        .checked_add(root_count)
                                        .expect("mailbox root selection work fits usize");
                                    prepare_native_mailbox_payload(
                                        heap,
                                        lease,
                                        &roots[..root_count],
                                        budget,
                                    )
                                    .map(|detach| (detach, live_token, message_kind))
                                },
                            )
                            .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)??;
                        (
                            ResidentNativeMailboxCandidate::Any(candidate, message_kind),
                            detach,
                            live_token,
                        )
                    }
                    selection @ (NativeMailboxTakeMode::AliasRequest(..)
                    | NativeMailboxTakeMode::AliasRequestCleanup(..)
                    | NativeMailboxTakeMode::Refs { .. }
                    | NativeMailboxTakeMode::System) => {
                        let candidate = if matches!(
                            selection,
                            NativeMailboxTakeMode::AliasRequestCleanup(..)
                        ) {
                            process.next_native_request_cleanup_candidate()?
                        } else {
                            process.next_selected_native_ref_candidate()?
                        };
                        let Some(candidate) = candidate else {
                            return Ok(None);
                        };
                        let parent = process.parent.as_ref();
                        let prepared = process
                            .inbox
                            .with_resident_mailbox_await_candidate_words(
                                &candidate,
                                |payload, live_trace| {
                                    let mut matched = None;
                                    let mut message_kind = Ok(ResidentNativeMessageKind::Message);
                                    heap.with_term_ref(payload, &mut |message| {
                                        if matches!(selection, NativeMailboxTakeMode::System) {
                                            message_kind =
                                                resident_parent_exit_kind(&message, parent);
                                        }
                                        matched = Some(match selection {
                                            NativeMailboxTakeMode::System => {
                                                resident_system_message_match(message, parent)
                                            }
                                            NativeMailboxTakeMode::Refs { refs, .. } => {
                                                resident_fiber_receive_match(
                                                    message,
                                                    ResidentFiberReceiveSelection::Refs(refs),
                                                )
                                            }
                                            NativeMailboxTakeMode::AliasRequest(refs) => {
                                                resident_fiber_receive_match(
                                                    message,
                                                    ResidentFiberReceiveSelection::AliasRequests(
                                                        refs,
                                                    ),
                                                )
                                            }
                                            NativeMailboxTakeMode::AliasRequestCleanup(refs) => {
                                                resident_fiber_receive_match(
                                                    message,
                                                    ResidentFiberReceiveSelection::AliasRequests(
                                                        refs,
                                                    ),
                                                )
                                            }
                                            NativeMailboxTakeMode::Any
                                            | NativeMailboxTakeMode::Service
                                            | NativeMailboxTakeMode::Metadata => unreachable!(),
                                        });
                                    })
                                    .map_err(ResidentNativeMailboxTakeFailure::Term)?;
                                    let message_kind = message_kind
                                        .map_err(ResidentNativeMailboxTakeFailure::Projection)?;
                                    let Some((watched_index, kind)) = matched
                                        .expect("one successful native ref lend invokes its reader")
                                        .map_err(ResidentNativeMailboxTakeFailure::Projection)?
                                    else {
                                        return Ok(None);
                                    };
                                    if matches!(
                                        selection,
                                        NativeMailboxTakeMode::AliasRequest(..)
                                            | NativeMailboxTakeMode::AliasRequestCleanup(..)
                                    ) && kind == ResidentFiberReceiveMatchKind::Other
                                    {
                                        return Ok(None);
                                    }
                                    let live_token = live_trace.is_some();
                                    let roots =
                                        [payload, live_trace.map_or(payload, |(label, _)| label)];
                                    let root_count = 1 + usize::from(live_token);
                                    work_performed = work_performed
                                        .checked_add(root_count)
                                        .expect("mailbox root selection work fits usize");
                                    prepare_native_mailbox_payload(
                                        heap,
                                        lease,
                                        &roots[..root_count],
                                        budget,
                                    )
                                    .map(|detach| {
                                        Some((
                                            detach,
                                            live_token,
                                            watched_index,
                                            kind,
                                            message_kind,
                                        ))
                                    })
                                },
                            )
                            .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)??;
                        let Some((detach, live_token, watched_index, kind, message_kind)) =
                            prepared
                        else {
                            process.advance_selected_native_ref_candidate(&candidate)?;
                            work_performed = 1;
                            return Err(ResidentNativeMailboxTakeFailure::Pending);
                        };
                        (
                            ResidentNativeMailboxCandidate::Refs(
                                candidate,
                                watched_index,
                                kind,
                                message_kind,
                            ),
                            detach,
                            live_token,
                        )
                    }
                };
                match detach {
                    NativeMailboxPayload::Inline(payload) => {
                        return commit_native_mailbox_take(
                            process, candidate, payload, None, false,
                        );
                    }
                    NativeMailboxPayload::Detach(detach) => (
                        None,
                        ResidentNativeMailboxDetachSession {
                            detach,
                            candidate,
                            live_token,
                        },
                    ),
                }
            }
        };

        // Signal folding runs between bounded detach turns. Its removals or a
        // newly preferred receive lane can invalidate the original coordinate.
        // Revalidate before doing more work, and retire only the duplicated detach
        // roots on retry. The inbox payload and trace token remain unconsumed.
        let current = match &session.candidate {
            ResidentNativeMailboxCandidate::Metadata { .. } => true,
            ResidentNativeMailboxCandidate::Any(candidate, _) => process
                .inbox
                .with_resident_fiber_receive_candidate_words(candidate, |_, _| ())
                .is_ok(),
            ResidentNativeMailboxCandidate::Refs(candidate, ..) => process
                .inbox
                .with_resident_mailbox_await_candidate_words(candidate, |_, _| ())
                .is_ok(),
        };
        if !current {
            cancel_native_mailbox_detach(process, session, retirement);
            // Cancellation is a bounded transition. Keep the owner runnable so
            // the current mailbox front is reconsidered without another arrival.
            return Err(ResidentNativeMailboxTakeFailure::Pending);
        }
        // A fitting first turn keeps its preparation local. Only a real yield
        // needs process-owned roots and a nonwrapping continuation generation.
        if session.live_token
            && let Err(failure) = process.prepare_resident_native_mailbox_cold_state()
        {
            cancel_native_mailbox_detach(process, session, retirement);
            return Err(failure);
        }
        let advance = heap.advance_owned_term_cohort_detach_with_budget(
            lease,
            &mut session.detach,
            budget.saturating_sub(work_performed),
        );
        work_performed = work_performed
            .checked_add(advance.work_performed)
            .expect("native-mailbox selection and detach receipt fits usize");
        let progress = match advance.result {
            Ok(progress) => progress,
            Err(failure) => {
                return Err(retain_or_cancel_native_mailbox_detach_failure(
                    process, request, session, failure, retirement,
                ));
            }
        };
        match progress {
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Pending => {
                retain_native_mailbox_detach(process, request, session, retirement)?;
                Err(ResidentNativeMailboxTakeFailure::Pending)
            }
            dreamvm_gc::ProcessOwnedTermCohortDetachProgress::Ready => {
                let finish = heap.finish_owned_term_cohort_detach(lease, &mut session.detach);
                work_performed = work_performed
                    .checked_add(finish.work_performed)
                    .expect("native-mailbox finish receipt fits usize");
                let cohort = match finish.result {
                    Ok(cohort) => cohort,
                    Err(failure) => {
                        return Err(retain_or_cancel_native_mailbox_detach_failure(
                            process, request, session, failure, retirement,
                        ));
                    }
                };
                let ResidentNativeMailboxDetachSession {
                    detach: _,
                    candidate,
                    live_token,
                } = session;
                if let ResidentNativeMailboxCandidate::Metadata { parent } = candidate {
                    return Ok(Some(NativeMailboxTaken::Metadata(
                        ResidentNativeSysMetadata {
                            parent,
                            dictionary_roles: cohort.into_exact_terms(),
                        },
                    )));
                }
                let mut roles = cohort.into_terms();
                let payload = roles
                    .next()
                    .expect("one native-mailbox detach retains its payload role");
                let live_label = if live_token {
                    Some(
                        roles
                            .next()
                            .expect("one live native token retains its label role"),
                    )
                } else {
                    None
                };
                assert!(
                    roles.next().is_none(),
                    "one native-mailbox detach consumes every declared role"
                );
                commit_native_mailbox_take(process, candidate, payload, live_label, live_token)
            }
        }
    })();
    ResidentNativeMailboxTakeOutcome {
        work_performed,
        result,
    }
}

fn commit_native_mailbox_take(
    process: &mut Process,
    candidate: ResidentNativeMailboxCandidate,
    payload: OwnedTerm,
    live_label: Option<OwnedTerm>,
    live_token: bool,
) -> Result<Option<NativeMailboxTaken>, ResidentNativeMailboxTakeFailure> {
    let (token, kind, message_kind) = match candidate {
        ResidentNativeMailboxCandidate::Metadata { .. } => {
            unreachable!("metadata returns its original cohort before message removal")
        }
        ResidentNativeMailboxCandidate::Any(candidate, message_kind) => (
            process.inbox.commit_resident_receive_candidate(candidate),
            None,
            message_kind,
        ),
        ResidentNativeMailboxCandidate::Refs(candidate, watched_index, kind, message_kind) => {
            let token = process
                .inbox
                .commit_resident_native_ref_candidate(candidate)
                .map_err(|_| ResidentNativeMailboxTakeFailure::StaleCandidate)?;
            process.clear_selected_native_ref_scan();
            (token, Some((watched_index, kind)), message_kind)
        }
    };
    let token = token.into_seq_trace_token();
    let trace = match token {
        ResidentInboxMsgToken::Undefined => {
            assert!(!live_token);
            None
        }
        ResidentInboxMsgToken::Nil => {
            assert!(!live_token);
            process.flags.seq_trace_token = None;
            None
        }
        ResidentInboxMsgToken::Token(token) if !token.is_current() => {
            process.retire_stale_seq_trace_state();
            None
        }
        ResidentInboxMsgToken::Token(token) => {
            assert!(live_token);
            let rare = process
                .rare
                .as_deref_mut()
                .expect("a live native-mailbox token preallocates receiver cold state");
            let metadata =
                install_arrived_seq_trace_token(&mut process.flags.seq_trace_token, rare, token);
            Some(crate::OwnedSeqTraceToken::new(
                live_label.expect("one live token detaches its exact label"),
                metadata,
            ))
        }
        ResidentInboxMsgToken::MonitorDown(_) => {
            unreachable!("the inbox terminal unwraps monitor-DOWN metadata")
        }
    };
    Ok(Some(NativeMailboxTaken::Message(
        payload,
        trace,
        kind,
        message_kind,
    )))
}
