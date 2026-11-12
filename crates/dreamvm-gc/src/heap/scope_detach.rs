//! Detaching owned terms, cohorts and exit fanouts from a process scope.

use super::*;

#[path = "selected_owned_send.rs"]
mod selected_owned_send;
pub use selected_owned_send::{
    ProcessSelectedOwnedSendPreparation, ProcessSelectedOwnedSendPreparationTransfer,
};

#[cfg(test)]
thread_local! {
    static REJECT_COHORT_CORE_ADMISSION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
pub(super) fn reject_next_cohort_core_admission() {
    REJECT_COHORT_CORE_ADMISSION.with(|reject| reject.set(true));
}

/// Why one process-owned execution value could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermDetachFailure {
    /// The source word is malformed, stale, foreign, or not a BEAM value.
    Source(RegionSetTermRefRejection),
    /// A source immediate could not project canonical identity.
    Projection(RegionSetTermProjectionRejection),
    /// A validated inline source could not enter the portable representation.
    PortableImmediate(PortableImmediateRejection),
    /// The compound value could not complete its pre-pin cohort preparation.
    Cohort(ProcessOwnedTermCohortDetachFailure),
    /// The one-root detach returned a different output cardinality.
    RootCardinality {
        /// Number of immutable roots produced by the compound role.
        observed: usize,
    },
}

/// One synchronous owned-term detach result with its complete physical work.
#[doc(hidden)]
pub struct ProcessOwnedTermDetachStep<T = OwnedTerm> {
    pub work_performed: usize,
    pub result: Result<T, ProcessOwnedTermDetachFailure>,
}

/// One synchronous DetachedTerm result with its complete physical work.
#[doc(hidden)]
pub struct ProcessDetachedTermDetachStep<T = DetachedTerm> {
    pub work_performed: usize,
    pub result: Result<T, ProcessDetachedTermDetachFailure>,
}

/// One tuple-child detach result with its complete physical work.
#[doc(hidden)]
pub struct ProcessOwnedTupleElementDetachStep<T = OwnedTerm> {
    pub work_performed: usize,
    pub result: Result<T, ProcessOwnedTupleElementDetachFailure>,
}

/// Why one process-owned value could not become a move-only detached value.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermDetachFailure {
    /// RegionSet classification or inverse copy rejected before publication.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Why one prepared resident build could not publish a detached result.
///
/// `Build` is a prepublication rejection: every admitted source root remains
/// available for retry. `Detach` follows the resident owner swap but still
/// precedes reply publication; callers must contain it as a fatal target-side
/// settlement rather than retrying an unrooted constructed result.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ProcessDetachedTermBuildFailure {
    /// Direct construction rejected before replacing the resident owner.
    Build(RegionSetTermBuildRejection),
    /// The committed resident result could not enter detached ownership.
    Detach(RegionSetDetachedTermDetachRejection),
}

/// Why one tuple child could not become an immutable owner.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTupleElementDetachFailure {
    /// The source tuple or requested child could not be projected.
    Projection(RegionSetTermProjectionRejection),
    /// The source was not a tuple with the requested child.
    NotTuple,
    /// The projected child could not become an immutable owner.
    Detach(ProcessOwnedTermDetachFailure),
}

/// Why one exact process-owned root cohort could not become immutable.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachFailure {
    /// A terminal cohort must contain at least one semantic role.
    Empty,
    /// Exact projection or output scratch could not be reserved.
    Scratch,
    /// One source word is malformed, stale, foreign, or not a BEAM value.
    Source {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact source-owner rejection.
        rejection: RegionSetTermRefRejection,
    },
    /// One source immediate could not project canonical identity.
    Projection {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact lexical projection rejection.
        rejection: RegionSetTermProjectionRejection,
    },
    /// A validated inline source could not enter the portable representation.
    PortableImmediate {
        /// Caller-defined role ordinal.
        index: usize,
        /// Exact portable-immediate rejection.
        rejection: PortableImmediateRejection,
    },
    /// The compound source cohort could not be copied into one unique Fragment.
    Fragment(RegionSetFragmentDetachRejection),
    /// The unique Fragment could not publish its complete immutable roots.
    Publication(OwnedTermPublicationRejection),
    /// The detach kernel did not publish the exact compound-role cardinality.
    RootCardinality {
        /// Number of compound roles selected from the source cohort.
        expected: usize,
        /// Number of immutable roots published by the consumed Fragment.
        observed: usize,
    },
    /// The final ordered roles could not publish as one exact cohort.
    Cohort(OwnedTermCohortRejection),
}

impl From<RegionSetFragmentDetachRejection> for ProcessOwnedTermCohortDetachFailure {
    fn from(rejection: RegionSetFragmentDetachRejection) -> Self {
        Self::Fragment(rejection)
    }
}

/// Why one preallocated owner-exit fanout could not detach its source roles.
#[derive(Debug)]
#[doc(hidden)]
pub enum ProcessOwnedTermFanoutDetachFailure {
    EmptySources,
    EmptyDestinations,
    DestinationArity {
        destination: usize,
        requested: usize,
        available: usize,
    },
    Scratch,
    Detach(ProcessOwnedTermCohortDetachFailure),
    Cohort {
        destination: usize,
        rejection: OwnedTermCohortRejection,
    },
}

/// One bounded step of a process-owned cohort detach.
#[doc(hidden)]
pub enum ProcessOwnedTermCohortDetachProgress {
    /// One cooperative unit remains before publication is ready.
    Pending,
    /// The prepared source cohort can now be consumed atomically.
    Ready,
}

/// One detach result with the physical work performed even on refusal.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachStep<T = ProcessOwnedTermCohortDetachProgress> {
    pub work_performed: usize,
    pub result: Result<T, ProcessOwnedTermCohortDetachFailure>,
}

/// Original selected-send role layout paired with TERM's bounded observation.
/// Inline roles keep their original positions even though detach omits them.
#[doc(hidden)]
pub struct ProcessSelectedSendCopyObservation {
    purposes: Vec<dreamvm_term::SelectedSendCopyRole>,
    compound_purposes: Vec<dreamvm_term::SelectedSendCopyRole>,
    mapping: Vec<Option<usize>>,
    observation: Option<dreamvm_term::SelectedSendCopyObservation>,
    completed: bool,
}

impl core::fmt::Debug for ProcessSelectedSendCopyObservation {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ProcessSelectedSendCopyObservation")
            .field("roles", &self.mapping.len())
            .field(
                "compound_roles",
                &self.mapping.iter().filter(|role| role.is_some()).count(),
            )
            .field("completed", &self.completed)
            .finish_non_exhaustive()
    }
}

impl ProcessSelectedSendCopyObservation {
    /// Frozen copy purpose of one original source role.
    #[must_use]
    pub fn role_purpose(&self, role: usize) -> Option<dreamvm_term::SelectedSendCopyRole> {
        self.purposes.get(role).copied()
    }

    /// Occurrence-expanded fee words for one original input role.
    #[must_use]
    pub fn role_words(&self, role: usize) -> Option<usize> {
        if !self.completed
            || self
                .observation
                .as_ref()
                .is_some_and(|observation| observation.requires_reprice())
        {
            return None;
        }
        match *self.mapping.get(role)? {
            None => Some(0),
            Some(index) => self.observation.as_ref()?.role_words(index),
        }
    }

    /// Complete paid-role fees for the selected send's captured prefix.
    /// The payload is role zero and an optional ordinary token label is role
    /// one. No partial inline-payload success can hide an invalidated label.
    #[must_use]
    pub fn paid_copy_words(&self) -> Option<(usize, Option<usize>)> {
        if self.role_purpose(0)? != dreamvm_term::SelectedSendCopyRole::PayloadLitopt {
            return None;
        }
        let payload = self.role_words(0)?;
        let label = if self.role_purpose(1) == Some(dreamvm_term::SelectedSendCopyRole::Ordinary) {
            Some(self.role_words(1)?)
        } else {
            None
        };
        Some((payload, label))
    }

    /// Consume a completed fee without retaining any literal Area ownership.
    ///
    /// A fitting publisher can discard this plain metadata under its stable
    /// source loan. Observations owning Areas still require final claims and
    /// post-loan retirement through the ordinary selected-send transaction.
    ///
    /// # Errors
    /// Returns the complete unchanged observation when incomplete, stale or
    /// retaining any original Area or admission owner.
    #[doc(hidden)]
    #[inline]
    #[allow(
        clippy::result_large_err,
        reason = "refusal preserves the original observation without allocating"
    )]
    pub fn try_into_unretained_copy_words(self) -> Result<(usize, Option<usize>), Self> {
        if self
            .observation
            .as_ref()
            .is_some_and(|copy| copy.retains_literal_area_owners())
        {
            return Err(self);
        }
        let Some(words) = self.paid_copy_words() else {
            return Err(self);
        };
        Ok(words)
    }

    /// Acquire final, allocation-free claims, or request owning preparation.
    /// The guard must end before yielding or returning a publication refusal.
    ///
    /// # Errors
    /// Returns changed literal eligibility or admission counter overflow.
    pub fn try_admit_literal_areas(
        &mut self,
    ) -> Result<
        Option<dreamvm_term::SelectedSendLiteralClaims<'_>>,
        dreamvm_term::SelectedSendLiteralAdmissionFailure,
    > {
        if !self.completed {
            return Err(dreamvm_term::SelectedSendLiteralAdmissionFailure::NeedsReprice);
        }
        self.observation
            .as_mut()
            .map(|observation| observation.try_admit_literal_areas())
            .transpose()
    }
}

/// Move-only process owner for one bounded immutable cohort detach.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSession {
    pub(super) core: Box<[ProcessOwnedTermCohortDetachCore; 1]>,
    pub(super) detach: Option<RegionSetFragmentDetachSession>,
}

/// Custody-neutral storage admitted before the source transaction starts.
pub(super) struct ProcessOwnedTermCohortDetachCore {
    selected_copy: Option<ProcessSelectedSendCopyObservation>,
    pub(super) roots: Vec<ExecutionWord>,
    pub(super) root_cursor: usize,
    pub(super) roles: Vec<ProcessOwnedTermCohortProjection>,
    pub(super) compound_roots: Vec<ExecutionWord>,
    pub(super) outputs: Vec<OwnedTerm>,
    pub(super) compound_count: usize,
    pub(super) copy_literals: bool,
    pub(super) detach_started: bool,
    pub(super) publication: Option<dreamvm_term::RegionSetFragmentDetachPublication>,
    pub(super) root_iter: Option<dreamvm_term::OwnedTermIter>,
    pub(super) role_cursor: usize,
    pub(super) cohort_preparation: Option<dreamvm_term::OwnedTermCohortPreparation>,
    pub(super) prepared_cohort: Option<OwnedTermCohort>,
}

/// Inert custody of the original bounded source transaction and its outputs.
#[doc(hidden)]
#[must_use = "source transaction custody must restore or retire"]
pub struct ProcessOwnedTermCohortDetachSessionTransfer {
    pub(super) core: Box<[ProcessOwnedTermCohortDetachCore; 1]>,
    pub(super) detach: Option<dreamvm_term::RegionSetFragmentDetachSessionTransfer>,
}

/// Immutable outputs withdrawn from a cancelled process cohort detach.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachCancellation {
    inner: ProcessOwnedTermCohortDetachCancellationInner,
}

enum ProcessOwnedTermCohortDetachCancellationInner {
    Fragment(dreamvm_term::RegionSetFragmentDetachCancellation),
    SelectedOwnedSend {
        detach: dreamvm_term::RegionSetFragmentDetachCancellation,
        core: Box<[selected_owned_send::ProcessSelectedOwnedSendCore; 1]>,
    },
    Cohort {
        core: Box<[ProcessOwnedTermCohortDetachCore; 1]>,
        detach: Option<dreamvm_term::RegionSetFragmentDetachCancellation>,
    },
}

impl ProcessOwnedTermCohortDetachCancellation {
    pub(super) fn from_fragment_detach(
        detach: dreamvm_term::RegionSetFragmentDetachCancellation,
    ) -> Self {
        Self {
            inner: ProcessOwnedTermCohortDetachCancellationInner::Fragment(detach),
        }
    }

    /// Retire all partial outputs, preserving the first cleanup incident.
    ///
    /// # Errors
    /// Returns the first panic after the remaining outputs retire.
    pub fn retire(self) -> std::thread::Result<()> {
        let mut incident = None;
        let mut record = |result: std::thread::Result<()>| {
            if let Err(error) = result {
                if incident.is_none() {
                    incident = Some(error);
                } else if let Err(payload) =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(error)))
                {
                    core::mem::forget(payload);
                }
            }
        };
        let (core, detach) = match self.inner {
            ProcessOwnedTermCohortDetachCancellationInner::Fragment(detach) => {
                return detach.retire();
            }
            ProcessOwnedTermCohortDetachCancellationInner::SelectedOwnedSend { detach, core } => {
                let [selected_owned_send::ProcessSelectedOwnedSendCore { copy, previous }] = *core;
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        drop(copy);
                    },
                )));
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || {
                        drop(previous);
                    },
                )));
                record(detach.retire());
                return incident.map_or(Ok(()), Err);
            }
            ProcessOwnedTermCohortDetachCancellationInner::Cohort { core, detach } => {
                (core, detach)
            }
        };
        let [
            ProcessOwnedTermCohortDetachCore {
                roots,
                roles,
                compound_roots,
                outputs,
                publication,
                root_iter,
                cohort_preparation,
                prepared_cohort,
                selected_copy,
                root_cursor: _,
                compound_count: _,
                copy_literals: _,
                detach_started: _,
                role_cursor: _,
            },
        ] = *core;
        drop(roots);
        drop(compound_roots);
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || {
                drop(selected_copy);
            },
        )));
        for role in roles {
            if let ProcessOwnedTermCohortProjection::Inline(owned) = role {
                record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                    || drop(owned),
                )));
            }
        }
        for output in outputs {
            record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
                || drop(output),
            )));
        }
        if let Some(detach) = detach {
            record(detach.retire());
        }
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(publication),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(root_iter),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(cohort_preparation),
        )));
        record(std::panic::catch_unwind(std::panic::AssertUnwindSafe(
            || drop(prepared_cohort),
        )));
        incident.map_or(Ok(()), Err)
    }
}

impl ProcessOwnedTermCohortDetachSession {
    /// Move the completed observation beside the returned original role cohort.
    /// Call after successful `finish_owned_term_cohort_detach` and retain it
    /// through trace preparation and any final publication retry.
    #[doc(hidden)]
    pub fn take_selected_send_copy_observation(
        &mut self,
    ) -> Option<ProcessSelectedSendCopyObservation> {
        if self.core[0]
            .selected_copy
            .as_ref()
            .is_none_or(|copy| !copy.completed)
            || self.core[0].prepared_cohort.is_some()
            || !self.core[0].detach_started
            || self.core[0].publication.is_some()
            || self.detach.is_some()
        {
            return None;
        }
        self.core[0].selected_copy.take()
    }

    /// Consume execution seats locally and retain only immutable partial outputs.
    #[must_use]
    pub fn into_cancellation(self) -> ProcessOwnedTermCohortDetachCancellation {
        ProcessOwnedTermCohortDetachCancellation {
            inner: ProcessOwnedTermCohortDetachCancellationInner::Cohort {
                core: self.core,
                detach: self
                    .detach
                    .map(RegionSetFragmentDetachSession::into_cancellation),
            },
        }
    }

    /// Visit every source root retained by the suspended lower transaction.
    pub fn visit_roots_mut<'roots>(&'roots mut self, visit: impl FnMut(&'roots mut ExecutionWord)) {
        let mut visit = visit;
        let Self { core, detach } = self;
        let core = &mut core[0];
        for root in &mut core.roots {
            visit(root);
        }
        for root in &mut core.compound_roots {
            visit(root);
        }
        if let Some(detach) = detach {
            detach.visit_roots_mut(&mut visit);
        }
        if let Some(publication) = &mut core.publication {
            publication.visit_roots_mut(visit);
        }
    }

    /// Exact number of roots exposed by [`Self::visit_roots_mut`].
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.detach
            .as_ref()
            .map_or(0, RegionSetFragmentDetachSession::root_count)
            + self.core[0].roots.len()
            + self.core[0].compound_roots.len()
            + self.core[0].publication.as_ref().map_or(
                0,
                dreamvm_term::RegionSetFragmentDetachPublication::root_count,
            )
    }
}

/// Why one replacement owner-exit reason could not enter its exact fanout.
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum ReplacementOwnerExitFanoutRejection {
    /// The mandatory external reason destination is absent.
    EmptyDestinations,
    /// A singular replacement reason cannot populate a multi-role cohort.
    DestinationArity {
        /// Destination ordinal in caller-defined publication order.
        destination: usize,
        /// Requested destination role count.
        requested: usize,
    },
    /// Exact destination or outer fanout storage could not be reserved.
    Storage,
}

/// Recoverable replacement owner-exit fanout failure.
///
/// The reason remains valid because every fallible allocation and schema
/// check completes before its sealed owner is duplicated or moved.
#[derive(Debug)]
#[doc(hidden)]
pub struct ReplacementOwnerExitFanoutFailure {
    reason: OwnedTerm,
    rejection: ReplacementOwnerExitFanoutRejection,
}

impl ReplacementOwnerExitFanoutFailure {
    /// Borrow the exact pre-consumption rejection.
    #[must_use]
    pub fn rejection(&self) -> &ReplacementOwnerExitFanoutRejection {
        &self.rejection
    }

    /// Recover the intact replacement reason and exact rejection.
    pub fn into_parts(self) -> (OwnedTerm, ReplacementOwnerExitFanoutRejection) {
        (self.reason, self.rejection)
    }
}

/// One exact destination-ordered fanout of immutable owned-term cohorts.
#[doc(hidden)]
#[must_use = "every owned-term cohort must publish or retire"]
pub struct OwnedTermFanout {
    cohorts: Box<[OwnedTermCohort]>,
}

/// Allocation-free consuming iteration over an owner-exit fanout.
#[doc(hidden)]
pub struct OwnedTermFanoutIntoIter {
    cohorts: std::vec::IntoIter<OwnedTermCohort>,
}

impl OwnedTermFanout {
    /// Consume the fanout in exact caller-defined destination order.
    #[must_use]
    pub fn into_cohorts(self) -> OwnedTermFanoutIntoIter {
        OwnedTermFanoutIntoIter {
            cohorts: self.cohorts.into_vec().into_iter(),
        }
    }
}

impl Iterator for OwnedTermFanoutIntoIter {
    type Item = OwnedTermCohort;

    fn next(&mut self) -> Option<Self::Item> {
        self.cohorts.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.cohorts.size_hint()
    }
}

impl DoubleEndedIterator for OwnedTermFanoutIntoIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.cohorts.next_back()
    }
}

/// Duplicate one sealed replacement reason into exact one-role exit cohorts.
///
/// Deferred Rust-host terminal producers can replace a previously prepared
/// owner-exit reason after the source process heap is no longer available.
/// This purpose-bound boundary accepts only one role per destination. Existing
/// trace-label roles remain owned by the prepared transaction and are not
/// detached or cloned again.
///
/// Every destination vector and the outer fanout vector are reserved before
/// the source reason is consumed. The terminal phase clones only the opaque
/// immutable owner capability and moves the original into the final cohort;
/// it performs no allocation and exposes no term view or process heap.
/// Resource owners remain valid local carriers through the shared backing.
/// Match contexts and non-values cannot enter [`OwnedTerm`].
///
/// # Errors
///
/// Returns the intact reason with an empty-destination, non-singular arity, or
/// exact-storage rejection. No error publishes a destination cohort.
#[doc(hidden)]
pub fn fanout_replacement_owner_exit_reason(
    reason: OwnedTerm,
    destination_arities: &[core::num::NonZeroUsize],
) -> Result<OwnedTermFanout, ReplacementOwnerExitFanoutFailure> {
    let reject = |reason, rejection| ReplacementOwnerExitFanoutFailure { reason, rejection };
    if destination_arities.is_empty() {
        return Err(reject(
            reason,
            ReplacementOwnerExitFanoutRejection::EmptyDestinations,
        ));
    }
    for (destination, arity) in destination_arities.iter().copied().enumerate() {
        if arity.get() != 1 {
            return Err(reject(
                reason,
                ReplacementOwnerExitFanoutRejection::DestinationArity {
                    destination,
                    requested: arity.get(),
                },
            ));
        }
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Destinations,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut destinations = Vec::new();
    if destinations
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || destinations.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    for _ in destination_arities {
        if take_replacement_owner_exit_fanout_storage_fault(
            ReplacementOwnerExitFanoutStorageFault::DestinationRole,
        ) {
            return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
        }
        let storage = match OwnedTermCohort::reserve_exact_storage(1) {
            Ok(storage) => storage,
            Err(_) => {
                return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
            }
        };
        destinations.push(storage);
    }

    if take_replacement_owner_exit_fanout_storage_fault(
        ReplacementOwnerExitFanoutStorageFault::Cohorts,
    ) {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }
    let mut cohorts = Vec::new();
    if cohorts
        .try_reserve_exact(destination_arities.len())
        .is_err()
        || cohorts.capacity() != destination_arities.len()
    {
        return Err(reject(reason, ReplacementOwnerExitFanoutRejection::Storage));
    }

    // All fallible work ends above this line. Clone only the sealed owner and
    // move the original into the final preallocated one-role destination.
    let mut source = Some(reason);
    let last = destinations.len() - 1;
    for (destination, mut storage) in destinations.into_iter().enumerate() {
        let role = if destination == last {
            source
                .take()
                .expect("the final replacement destination owns the source")
        } else {
            source
                .as_ref()
                .expect("the replacement source lives through the final destination")
                .clone()
        };
        storage.push(role);
        let cohort = OwnedTermCohort::from_preallocated(storage)
            .expect("one preallocated role from one sealed owner is one cohort");
        cohorts.push(cohort);
    }
    debug_assert!(source.is_none());
    debug_assert_eq!(cohorts.len(), destination_arities.len());
    Ok(OwnedTermFanout {
        cohorts: cohorts.into_boxed_slice(),
    })
}

pub(super) enum ProcessOwnedTermProjection {
    Inline(Result<OwnedTerm, PortableImmediateRejection>),
    Compound,
}

pub(super) enum ProcessOwnedTermCohortProjection {
    Inline(OwnedTerm),
    Compound,
}

impl ProcessTermScope<'_> {
    /// Detach one mailbox payload and its optional live trace label together.
    ///
    /// The two-root form is one Fragment graph, so aliases and lease loci
    /// shared by the payload and label remain shared. The source heap and both
    /// source words remain valid after this read-only operation. The returned
    /// owner is move-only and carries no source heap or root authority.
    ///
    /// # Errors
    ///
    /// Returns the exact term-domain, source-root, allocation, representation,
    /// structural, or Fragment publication rejection.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn detach_message_root_batch(
        &mut self,
        lease: &SchedulerTermLease,
        payload: ExecutionWord,
        live_label: Option<ExecutionWord>,
        io_reply_tag: &AtomIndex,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> RegionSetFragmentDetachStep<ProcessDetachedMessageRootBatch> {
        assert!(
            retirement.is_none(),
            "one detach uses one cancellation slot"
        );
        let mut fragment_retirement = None;
        let commit = self.region.owner_mut().detach_process_message_root_batch(
            lease,
            payload,
            live_label,
            io_reply_tag,
            &mut fragment_retirement,
        );
        if let Some(detach) = fragment_retirement {
            *retirement =
                Some(ProcessOwnedTermCohortDetachCancellation::from_fragment_detach(detach));
        }
        RegionSetFragmentDetachStep {
            work_performed: commit.work_performed,
            result: commit
                .result
                .map(|commit| ProcessDetachedMessageRootBatch { commit }),
        }
    }

    /// Detach one exact process-owned value into immutable ownership.
    ///
    /// Canonical atom, small, nil, and empty tuple leaves become portable values. A
    /// compound source uses the RegionSet root-batch detach and complete
    /// immutable publication path. Neither branch exposes the source word,
    /// heap owner, Fragment coordinate, or a legacy term representation.
    ///
    /// # Errors
    ///
    /// Returns a typed source, projection, portable-immediate, Fragment,
    /// publication, or exact-cardinality failure. Every failure leaves the
    /// source heap and source value valid.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn detach_owned_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> ProcessOwnedTermDetachStep<OwnedTerm> {
        assert!(
            retirement.is_none(),
            "one detach uses one cancellation slot"
        );
        let projection = self
            .region
            .with_term_ref(root, |term| {
                if let Some(value) = term.as_small() {
                    return Ok(ProcessOwnedTermProjection::Inline(
                        OwnedTerm::portable_small(value),
                    ));
                }
                if let Some(atom) = term.as_atom()? {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_atom(atom),
                    )));
                }
                if term.is_nil() {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_nil(),
                    )));
                }
                if term.tuple_arity()? == Some(0) {
                    return Ok(ProcessOwnedTermProjection::Inline(Ok(
                        OwnedTerm::portable_empty_tuple(),
                    )));
                }
                Ok(ProcessOwnedTermProjection::Compound)
            })
            .map_err(ProcessOwnedTermDetachFailure::Source)
            .and_then(|projection| projection.map_err(ProcessOwnedTermDetachFailure::Projection));
        let projection = match projection {
            Ok(projection) => projection,
            Err(error) => {
                return ProcessOwnedTermDetachStep {
                    work_performed: 0,
                    result: Err(error),
                };
            }
        };
        match projection {
            ProcessOwnedTermProjection::Inline(owned) => ProcessOwnedTermDetachStep {
                work_performed: 0,
                result: owned.map_err(ProcessOwnedTermDetachFailure::PortableImmediate),
            },
            ProcessOwnedTermProjection::Compound => {
                let cohort = self.detach_owned_term_cohort(lease, &[root], retirement);
                let work_performed = cohort.work_performed;
                let result = cohort
                    .result
                    .map_err(ProcessOwnedTermDetachFailure::Cohort)
                    .and_then(|cohort| {
                        let mut terms = cohort.into_terms();
                        let observed = terms.len();
                        if observed != 1 {
                            return Err(ProcessOwnedTermDetachFailure::RootCardinality {
                                observed,
                            });
                        }
                        terms
                            .next()
                            .ok_or(ProcessOwnedTermDetachFailure::RootCardinality { observed })
                    });
                ProcessOwnedTermDetachStep {
                    work_performed,
                    result,
                }
            }
        }
    }

    /// Detach one exact process-owned value into a move-only result.
    ///
    /// Classification, immediate minting, unique Fragment construction, and
    /// exact-one root selection remain below this process scope. No raw word,
    /// storage coordinate, or shared owner crosses the boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed detach rejection if the lease, source, or immutable
    /// destination preparation cannot be admitted.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn detach_term(
        &mut self,
        lease: &SchedulerTermLease,
        root: ExecutionWord,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> ProcessDetachedTermDetachStep<DetachedTerm> {
        assert!(
            retirement.is_none(),
            "one detach uses one cancellation slot"
        );
        let mut fragment_retirement = None;
        let detached = self
            .region
            .owner_mut()
            .detach_term(lease, root, &mut fragment_retirement);
        if let Some(detach) = fragment_retirement {
            *retirement =
                Some(ProcessOwnedTermCohortDetachCancellation::from_fragment_detach(detach));
        }
        ProcessDetachedTermDetachStep {
            work_performed: detached.work_performed,
            result: detached
                .result
                .map_err(ProcessDetachedTermDetachFailure::Detach),
        }
    }

    /// Detach one tuple child without exposing its execution word.
    ///
    /// Projection and immutable detachment remain inside this exact process
    /// scope. The caller receives only the move-only child owner; neither the
    /// intermediate word nor a pin can cross the authority boundary.
    ///
    /// # Errors
    ///
    /// Returns a typed projection, tuple-shape, or immutable-detach failure.
    /// Every failure leaves the tuple and its child rooted in the source
    /// process.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn detach_owned_tuple_element(
        &mut self,
        lease: &SchedulerTermLease,
        tuple: ExecutionWord,
        index: usize,
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> ProcessOwnedTupleElementDetachStep<OwnedTerm> {
        assert!(
            retirement.is_none(),
            "one detach uses one cancellation slot"
        );
        let mut child = self.nil();
        match self.project_tuple_element_into(tuple, index, &mut child) {
            Err(rejection) => {
                return ProcessOwnedTupleElementDetachStep {
                    work_performed: 0,
                    result: Err(ProcessOwnedTupleElementDetachFailure::Projection(rejection)),
                };
            }
            Ok(false) => {
                return ProcessOwnedTupleElementDetachStep {
                    work_performed: 0,
                    result: Err(ProcessOwnedTupleElementDetachFailure::NotTuple),
                };
            }
            Ok(true) => {}
        }
        let detached = self.detach_owned_term(lease, child, retirement);
        ProcessOwnedTupleElementDetachStep {
            work_performed: detached.work_performed,
            result: detached
                .result
                .map_err(ProcessOwnedTupleElementDetachFailure::Detach),
        }
    }

    /// Classify one source role inside the retained cohort cursor.
    fn project_cohort_root(
        &mut self,
        index: usize,
        root: ExecutionWord,
    ) -> Result<ProcessOwnedTermCohortProjection, ProcessOwnedTermCohortDetachFailure> {
        self.region
            .with_term_ref(root, |term| {
                if let Some(value) = term.as_small() {
                    return OwnedTerm::portable_small(value)
                        .map(ProcessOwnedTermCohortProjection::Inline)
                        .map_err(|rejection| {
                            ProcessOwnedTermCohortDetachFailure::PortableImmediate {
                                index,
                                rejection,
                            }
                        });
                }
                if let Some(atom) = term.as_atom().map_err(|rejection| {
                    ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                })? {
                    return Ok(ProcessOwnedTermCohortProjection::Inline(
                        OwnedTerm::portable_atom(atom),
                    ));
                }
                if term.is_nil() {
                    return Ok(ProcessOwnedTermCohortProjection::Inline(
                        OwnedTerm::portable_nil(),
                    ));
                }
                if term.tuple_arity().map_err(|rejection| {
                    ProcessOwnedTermCohortDetachFailure::Projection { index, rejection }
                })? == Some(0)
                {
                    return Ok(ProcessOwnedTermCohortProjection::Inline(
                        OwnedTerm::portable_empty_tuple(),
                    ));
                }
                Ok(ProcessOwnedTermCohortProjection::Compound)
            })
            .map_err(|rejection| ProcessOwnedTermCohortDetachFailure::Source { index, rejection })?
    }

    /// Preadmit one exact ordered cohort for bounded immutable detachment.
    #[doc(hidden)]
    pub fn start_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        self.start_owned_term_cohort_detach_inner(lease, roots, false)
    }

    /// Observe selected-send copy fees inside the original bounded detach.
    /// No literal admission is retained by this preparation.
    ///
    /// # Errors
    /// Returns role-cardinality mismatch, allocation refusal or detach refusal.
    #[doc(hidden)]
    pub fn start_selected_send_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
        purposes: Vec<dreamvm_term::SelectedSendCopyRole>,
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        if roots.len() != purposes.len() {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected: roots.len(),
                observed: purposes.len(),
            });
        }
        let mut compound_purposes = Vec::new();
        let mut mapping = Vec::new();
        compound_purposes
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        mapping
            .try_reserve_exact(roots.len())
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let mut session = self.start_owned_term_cohort_detach_inner(lease, roots, false)?;
        session.core[0].selected_copy = Some(ProcessSelectedSendCopyObservation {
            purposes,
            compound_purposes,
            mapping,
            observation: None,
            completed: false,
        });
        Ok(session)
    }

    /// Preadmit the original write cohort with OTP's forced literal copy.
    ///
    /// # Errors
    /// Returns the original cohort projection or detach admission rejection.
    #[doc(hidden)]
    pub fn start_persistent_term_write_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        self.start_owned_term_cohort_detach_inner(lease, roots, true)
    }

    fn start_owned_term_cohort_detach_inner(
        &mut self,
        _lease: &SchedulerTermLease,
        roots: Vec<ExecutionWord>,
        copy_literals: bool,
    ) -> Result<ProcessOwnedTermCohortDetachSession, ProcessOwnedTermCohortDetachFailure> {
        if roots.is_empty() {
            return Err(ProcessOwnedTermCohortDetachFailure::Empty);
        }
        let root_count = roots.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        if roles.capacity() != root_count {
            return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
        }
        let mut compound_roots = Vec::new();
        compound_roots
            .try_reserve_exact(root_count)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        if compound_roots.capacity() != root_count {
            return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
        }
        let outputs = OwnedTermCohort::reserve_exact_storage(root_count)
            .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?;
        #[cfg(test)]
        if REJECT_COHORT_CORE_ADMISSION.with(|reject| reject.replace(false)) {
            return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
        }
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        if storage.capacity() != 1 {
            return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
        }
        storage.push(ProcessOwnedTermCohortDetachCore {
            selected_copy: None,
            roots,
            root_cursor: 0,
            roles,
            compound_roots,
            outputs,
            compound_count: 0,
            copy_literals,
            detach_started: false,
            publication: None,
            root_iter: None,
            role_cursor: 0,
            cohort_preparation: None,
            prepared_cohort: None,
        });
        let core = storage
            .into_boxed_slice()
            .try_into()
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        Ok(ProcessOwnedTermCohortDetachSession { core, detach: None })
    }

    /// Advance at most one charged unit of a bounded cohort detach.
    #[doc(hidden)]
    pub fn advance_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> ProcessOwnedTermCohortDetachStep {
        let ProcessOwnedTermCohortDetachSession {
            core,
            detach: detach_slot,
        } = session;
        let session = &mut core[0];
        let mut work_performed = 0usize;
        let result = (|| {
            let root_count = session.roots.len();
            if session.root_cursor < root_count && session.compound_roots.capacity() < root_count {
                session
                    .compound_roots
                    .try_reserve_exact(root_count)
                    .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
                if session.compound_roots.capacity() < root_count {
                    return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
                }
                return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
            }

            if session.root_cursor < session.roots.len() {
                let index = session.root_cursor;
                let root = session.roots[index];
                work_performed = 1;
                let role = self.project_cohort_root(index, root)?;
                if let Some(copy) = &mut session.selected_copy {
                    copy.compound_purposes
                        .try_reserve(1)
                        .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
                }
                if let Some(copy) = &mut session.selected_copy {
                    let compound = matches!(role, ProcessOwnedTermCohortProjection::Compound);
                    copy.mapping
                        .push(compound.then_some(session.compound_count));
                    if compound {
                        copy.compound_purposes.push(copy.purposes[index]);
                    }
                }
                if matches!(role, ProcessOwnedTermCohortProjection::Compound) {
                    session.compound_roots.push(root);
                    session.compound_count += 1;
                }
                session.roles.push(role);
                session.root_cursor += 1;
                return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
            }

            if !session.detach_started {
                if !session.compound_roots.is_empty() {
                    let roots = core::mem::take(&mut session.compound_roots);
                    let detach = if let Some(copy) = &mut session.selected_copy {
                        self.region.owner().start_selected_send_root_group_detach(
                            lease,
                            roots,
                            core::mem::take(&mut copy.compound_purposes),
                        )
                    } else if session.copy_literals {
                        self.region
                            .owner()
                            .start_owned_persistent_term_root_batch_detach(lease, roots)
                    } else {
                        self.region
                            .owner()
                            .start_owned_root_group_fragment_detach(lease, roots)
                    };
                    match detach {
                        Ok(detach) => *detach_slot = Some(detach),
                        Err(error) => {
                            session.roles.clear();
                            if let Some(copy) = &mut session.selected_copy {
                                copy.mapping.clear();
                                copy.compound_purposes.clear();
                            }
                            session.compound_count = 0;
                            session.root_cursor = 0;
                            session.outputs.clear();
                            return Err(ProcessOwnedTermCohortDetachFailure::Fragment(error));
                        }
                    }
                }
                session.roots.clear();
                session.detach_started = true;
                return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
            }

            if session.prepared_cohort.is_some() {
                return Ok(ProcessOwnedTermCohortDetachProgress::Ready);
            }

            if let Some(publication) = &mut session.publication {
                let refresh = publication.refresh_one_after_collection(self.region.owner(), lease);
                work_performed = work_performed.saturating_add(refresh.work_performed);
                match refresh
                    .result
                    .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?
                {
                    RegionSetFragmentDetachProgress::Pending => {
                        return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                    }
                    RegionSetFragmentDetachProgress::Ready if refresh.work_performed > 0 => {
                        return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                    }
                    RegionSetFragmentDetachProgress::Ready => {}
                }

                if session.root_iter.is_none() {
                    session.root_iter = publication.take_owned_roots();
                    if session.root_iter.is_none() {
                        return Err(ProcessOwnedTermCohortDetachFailure::Publication(
                            OwnedTermPublicationRejection::Roots(
                                SharedRootPublicationRejection::InvalidRoot,
                            ),
                        ));
                    }
                    return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                }

                if session.role_cursor < session.roles.len() {
                    work_performed = work_performed.saturating_add(1);
                    let role = &mut session.roles[session.role_cursor];
                    let output = match role {
                        ProcessOwnedTermCohortProjection::Inline(_) => {
                            let ProcessOwnedTermCohortProjection::Inline(owned) =
                                core::mem::replace(
                                    role,
                                    ProcessOwnedTermCohortProjection::Compound,
                                )
                            else {
                                unreachable!("the cohort role remains inline")
                            };
                            owned
                        }
                        ProcessOwnedTermCohortProjection::Compound => {
                            session.root_iter.as_mut().and_then(Iterator::next).ok_or(
                                ProcessOwnedTermCohortDetachFailure::RootCardinality {
                                    expected: session.compound_count,
                                    observed: session.role_cursor,
                                },
                            )?
                        }
                    };
                    session.outputs.push(output);
                    session.role_cursor += 1;
                    return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                }

                if session.cohort_preparation.is_none() {
                    work_performed = work_performed.saturating_add(1);
                    if session
                        .root_iter
                        .as_mut()
                        .is_some_and(|roots| roots.next().is_some())
                    {
                        return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                            expected: session.compound_count,
                            observed: session.compound_count.saturating_add(1),
                        });
                    }
                    if session.outputs.len() != session.roles.len() {
                        return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                            expected: session.compound_count,
                            observed: session.outputs.len().saturating_sub(
                                session.roles.len().saturating_sub(session.compound_count),
                            ),
                        });
                    }
                    session.cohort_preparation = Some(
                        OwnedTermCohort::prepare_preallocated(core::mem::take(
                            &mut session.outputs,
                        ))
                        .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?,
                    );
                    return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                }
                work_performed = work_performed.saturating_add(1);
                let preparation = session.cohort_preparation.as_mut().ok_or(
                    ProcessOwnedTermCohortDetachFailure::Cohort(OwnedTermCohortRejection::Storage),
                )?;
                if preparation
                    .advance_one()
                    .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?
                {
                    session.prepared_cohort = session
                        .cohort_preparation
                        .take()
                        .and_then(OwnedTermCohortPreparation::finish);
                    if session.prepared_cohort.is_none() {
                        return Err(ProcessOwnedTermCohortDetachFailure::Cohort(
                            OwnedTermCohortRejection::Storage,
                        ));
                    }
                    return Ok(ProcessOwnedTermCohortDetachProgress::Ready);
                }
                return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
            }

            let Some(detach) = detach_slot.as_mut() else {
                if session.role_cursor < session.roles.len() {
                    work_performed = work_performed.saturating_add(1);
                    let role = &mut session.roles[session.role_cursor];
                    let ProcessOwnedTermCohortProjection::Inline(owned) = role else {
                        return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                            expected: session.compound_count,
                            observed: 0,
                        });
                    };
                    let output = core::mem::replace(owned, OwnedTerm::portable_nil());
                    session.outputs.push(output);
                    session.role_cursor += 1;
                    return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                }
                if session.cohort_preparation.is_none() {
                    session.cohort_preparation = Some(
                        OwnedTermCohort::prepare_preallocated(core::mem::take(
                            &mut session.outputs,
                        ))
                        .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?,
                    );
                    return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
                }
                work_performed = work_performed.saturating_add(1);
                let preparation = session.cohort_preparation.as_mut().ok_or(
                    ProcessOwnedTermCohortDetachFailure::Cohort(OwnedTermCohortRejection::Storage),
                )?;
                if preparation
                    .advance_one()
                    .map_err(ProcessOwnedTermCohortDetachFailure::Cohort)?
                {
                    session.prepared_cohort = session
                        .cohort_preparation
                        .take()
                        .and_then(OwnedTermCohortPreparation::finish);
                    return if session.prepared_cohort.is_some() {
                        Ok(ProcessOwnedTermCohortDetachProgress::Ready)
                    } else {
                        Err(ProcessOwnedTermCohortDetachFailure::Cohort(
                            OwnedTermCohortRejection::Storage,
                        ))
                    };
                }
                return Ok(ProcessOwnedTermCohortDetachProgress::Pending);
            };

            let progress = self
                .region
                .owner()
                .advance_fragment_root_batch_detach(lease, detach);
            work_performed = work_performed.saturating_add(progress.work_performed);
            match progress
                .result
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?
            {
                RegionSetFragmentDetachProgress::Pending => {
                    Ok(ProcessOwnedTermCohortDetachProgress::Pending)
                }
                RegionSetFragmentDetachProgress::Ready => {
                    let detach =
                        detach_slot
                            .take()
                            .ok_or(ProcessOwnedTermCohortDetachFailure::Fragment(
                                RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                            ))?;
                    session.publication = Some(
                        self.region
                            .owner()
                            .prepare_fragment_root_batch_detach_publication(lease, detach)
                            .map_err(|failure| match failure {
                                RegionSetFragmentDetachPreparationFailure::Detach(rejection) => {
                                    ProcessOwnedTermCohortDetachFailure::Fragment(rejection)
                                }
                                RegionSetFragmentDetachPreparationFailure::Publication(
                                    rejection,
                                ) => ProcessOwnedTermCohortDetachFailure::Publication(rejection),
                            })?,
                    );
                    Ok(ProcessOwnedTermCohortDetachProgress::Pending)
                }
            }
        })();
        ProcessOwnedTermCohortDetachStep {
            work_performed,
            result,
        }
    }

    /// Advance a bounded turn of the existing detach transaction.
    ///
    /// Zero-work transitions also consume one call from the allowance, so a
    /// pending transaction cannot monopolize the current process loan.
    ///
    /// # Errors
    ///
    /// Returns the original detach rejection with its completed work receipt.
    #[doc(hidden)]
    pub fn advance_owned_term_cohort_detach_with_budget(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
        budget: usize,
    ) -> ProcessOwnedTermCohortDetachStep {
        let mut work_performed = 0usize;
        for _ in 0..budget {
            let step = self.advance_owned_term_cohort_detach(lease, session);
            work_performed = work_performed.saturating_add(step.work_performed);
            match step.result {
                Ok(ProcessOwnedTermCohortDetachProgress::Pending) if work_performed < budget => {}
                result => {
                    return ProcessOwnedTermCohortDetachStep {
                        work_performed,
                        result,
                    };
                }
            }
        }
        ProcessOwnedTermCohortDetachStep {
            work_performed,
            result: Ok(ProcessOwnedTermCohortDetachProgress::Pending),
        }
    }

    /// Rebind every source-relative receipt after a complete collection.
    #[doc(hidden)]
    pub fn refresh_owned_term_cohort_detach_after_collection(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> ProcessOwnedTermCohortDetachStep<usize> {
        let Some(detach) = &mut session.detach else {
            return ProcessOwnedTermCohortDetachStep {
                work_performed: 0,
                result: Ok(0),
            };
        };
        let step = self
            .region
            .owner()
            .refresh_fragment_root_batch_detach_after_collection(lease, detach);
        ProcessOwnedTermCohortDetachStep {
            work_performed: step.work_performed,
            result: step
                .result
                .map(|_| step.work_performed)
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment),
        }
    }

    /// Consume one ready lower transaction into its exact ordered cohort.
    #[doc(hidden)]
    pub fn finish_owned_term_cohort_detach(
        &mut self,
        lease: &SchedulerTermLease,
        session: &mut ProcessOwnedTermCohortDetachSession,
    ) -> ProcessOwnedTermCohortDetachStep<OwnedTermCohort> {
        let ProcessOwnedTermCohortDetachSession { core, detach } = session;
        let session = &mut core[0];
        let mut work_performed = 0usize;
        let result = (|| {
            if session.prepared_cohort.is_none() {
                return Err(ProcessOwnedTermCohortDetachFailure::Cohort(
                    OwnedTermCohortRejection::Storage,
                ));
            }
            if let Some(publication) = session.publication.as_mut() {
                let pin = self
                    .region
                    .owner_mut()
                    .pin_fragment_root_batch_detach_publication(lease, publication);
                work_performed = work_performed.saturating_add(pin.work_performed);
                pin.result
                    .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
                if let Some(copy) = &mut session.selected_copy {
                    copy.observation = publication.take_selected_send_copy_observation();
                }
                session.publication.take();
            } else if detach.is_some() {
                return Err(ProcessOwnedTermCohortDetachFailure::Fragment(
                    RegionSetFragmentDetachRejection::OwnerStorageInvariant,
                ));
            }
            let cohort = session.prepared_cohort.take().ok_or(
                ProcessOwnedTermCohortDetachFailure::Cohort(OwnedTermCohortRejection::Storage),
            )?;
            if let Some(copy) = &mut session.selected_copy {
                copy.completed = true;
            }
            Ok(cohort)
        })();
        ProcessOwnedTermCohortDetachStep {
            work_performed,
            result,
        }
    }

    /// Detach one ordered process-owned cohort into immutable ownership.
    ///
    /// Inline atom, small, and nil roles remain portable. Every compound role
    /// is copied by one RegionSet root-batch detach and therefore retains one
    /// shared Fragment backing and cross-role aliases. Projection and exact
    /// output scratch are prepared before the compound detach begins. No
    /// source word, heap owner, or Fragment coordinate is exposed.
    ///
    /// # Errors
    ///
    /// Returns the exact empty, scratch, source, projection, portable,
    /// Fragment, publication, cardinality, or final-cohort rejection. Every
    /// failure leaves the source heap and every source value valid.
    ///
    /// # Panics
    ///
    /// Panics if the supplied cancellation slot already owns another detach.
    pub fn detach_owned_term_cohort(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> ProcessOwnedTermCohortDetachStep<OwnedTermCohort> {
        assert!(
            retirement.is_none(),
            "one detach uses one cancellation slot"
        );
        let mut owned_roots = Vec::new();
        if owned_roots.try_reserve_exact(roots.len()).is_err()
            || owned_roots.capacity() != roots.len()
        {
            return ProcessOwnedTermCohortDetachStep {
                work_performed: 0,
                result: Err(ProcessOwnedTermCohortDetachFailure::Scratch),
            };
        }
        owned_roots.extend_from_slice(roots);
        let mut work_performed = roots.len();
        let mut session = match self.start_owned_term_cohort_detach(lease, owned_roots) {
            Ok(session) => session,
            Err(error) => {
                return ProcessOwnedTermCohortDetachStep {
                    work_performed,
                    result: Err(error),
                };
            }
        };
        loop {
            let step = self.advance_owned_term_cohort_detach(lease, &mut session);
            work_performed = work_performed.saturating_add(step.work_performed);
            match step.result {
                Err(error) => {
                    *retirement = Some(session.into_cancellation());
                    return ProcessOwnedTermCohortDetachStep {
                        work_performed,
                        result: Err(error),
                    };
                }
                Ok(ProcessOwnedTermCohortDetachProgress::Pending) => {}
                Ok(ProcessOwnedTermCohortDetachProgress::Ready) => {
                    let finish = self.finish_owned_term_cohort_detach(lease, &mut session);
                    work_performed = work_performed.saturating_add(finish.work_performed);
                    if finish.result.is_err() {
                        *retirement = Some(session.into_cancellation());
                    }
                    return ProcessOwnedTermCohortDetachStep {
                        work_performed,
                        result: finish.result,
                    };
                }
            }
        }
    }

    /// Detach one source cohort and preserve its ordered roles in each
    /// preallocated owner-exit destination.
    #[doc(hidden)]
    pub fn detach_owned_term_fanout(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &[ExecutionWord],
        destination_arities: &[core::num::NonZeroUsize],
        retirement: &mut Option<ProcessOwnedTermCohortDetachCancellation>,
    ) -> Result<OwnedTermFanout, ProcessOwnedTermFanoutDetachFailure> {
        (|| {
            if roots.is_empty() {
                return Err(ProcessOwnedTermFanoutDetachFailure::EmptySources);
            }
            if destination_arities.is_empty() {
                return Err(ProcessOwnedTermFanoutDetachFailure::EmptyDestinations);
            }

            let mut destinations = Vec::new();
            destinations
                .try_reserve_exact(destination_arities.len())
                .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
            if destinations.capacity() != destination_arities.len() {
                return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
            }
            for (destination, arity) in destination_arities.iter().copied().enumerate() {
                let requested = arity.get();
                if requested > roots.len() {
                    return Err(ProcessOwnedTermFanoutDetachFailure::DestinationArity {
                        destination,
                        requested,
                        available: roots.len(),
                    });
                }
                let storage =
                    OwnedTermCohort::reserve_exact_storage(requested).map_err(|rejection| {
                        ProcessOwnedTermFanoutDetachFailure::Cohort {
                            destination,
                            rejection,
                        }
                    })?;
                destinations.push(storage);
            }

            let mut cohorts = Vec::new();
            cohorts
                .try_reserve_exact(destination_arities.len())
                .map_err(|_| ProcessOwnedTermFanoutDetachFailure::Scratch)?;
            if cohorts.capacity() != destination_arities.len() {
                return Err(ProcessOwnedTermFanoutDetachFailure::Scratch);
            }

            let detached = self.detach_owned_term_cohort(lease, roots, retirement);
            let source = detached
                .result
                .map_err(ProcessOwnedTermFanoutDetachFailure::Detach)?
                .into_exact_terms();
            // Every destination is a nonempty prefix of this already
            // validated source cohort, and its exact backing was reserved
            // before detachment. The final seal repeats those ownership checks
            // without a fallible capacity or cross-backing case remaining.
            let seal = |destination, storage| {
                OwnedTermCohort::from_preallocated(storage).map_err(|rejection| {
                    ProcessOwnedTermFanoutDetachFailure::Cohort {
                        destination,
                        rejection,
                    }
                })
            };
            let mut destinations = destination_arities
                .iter()
                .copied()
                .zip(destinations)
                .enumerate();
            let (last_destination, (last_arity, mut last_storage)) = destinations
                .next_back()
                .expect("nonempty destination census was admitted");
            for (destination, (arity, mut storage)) in destinations {
                storage.extend(source[..arity.get()].iter().cloned());
                cohorts.push(seal(destination, storage)?);
            }
            let mut source = source.into_iter();
            last_storage.extend(source.by_ref().take(last_arity.get()));
            cohorts.push(seal(last_destination, last_storage)?);
            debug_assert_eq!(cohorts.len(), destination_arities.len());
            Ok(OwnedTermFanout {
                cohorts: cohorts.into_boxed_slice(),
            })
        })()
    }
}

/// Source-resident scalar classification for one selected I/O reply body.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessDetachedIoReplyShape {
    /// The body is an integer strictly greater than zero.
    PositiveInteger,
    /// The body is every other valid BEAM value.
    Other,
}

impl ProcessDetachedMessageRootBatch {
    /// Borrow the same-VM Internal ReplyAs identity, when classified.
    #[must_use]
    pub fn io_reply_as(&self) -> Option<&dreamvm_term::Ref> {
        self.commit.io_reply_as()
    }

    /// Consume a classified io reply into its sole selected detached value.
    #[must_use]
    pub fn into_selected_reply(
        self,
    ) -> Option<(
        dreamvm_term::Ref,
        DetachedTerm,
        ProcessDetachedIoReplyShape,
        Option<RegionSetFragmentDetachReport>,
    )> {
        self.commit
            .into_selected_reply()
            .map(|(reply_as, detached, positive_integer, report)| {
                let shape = if positive_integer {
                    ProcessDetachedIoReplyShape::PositiveInteger
                } else {
                    ProcessDetachedIoReplyShape::Other
                };
                (reply_as, detached, shape, report)
            })
    }

    /// Consume the whole typed Payload and SeqTraceLabel cohort for ordinary
    /// mailbox installation.
    #[must_use]
    pub fn into_mailbox(self) -> RegionSetDetachedMailboxCohort {
        self.commit.into_mailbox()
    }
}
