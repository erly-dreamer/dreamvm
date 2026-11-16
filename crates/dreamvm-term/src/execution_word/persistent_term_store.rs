//! Table-owned immutable term storage for selected `persistent_term` calls.

use core::mem::size_of;
use std::sync::Arc;

use super::fragment_lifecycle::{
    OwnedTerm, OwnedTermCohort, OwnedTermStorage, ResidentLiteralArea,
    ResidentLiteralAreaBuildRejection,
};
use super::owned_term_visit::{
    OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
    OwnedTermVisitCursorCapacityRejection, OwnedTermVisitCursorProgress,
    OwnedTermVisitCursorRejection,
};
use super::persistent_map::{PersistentRoot, PersistentTermValueSource};
use super::persistent_map_store::{
    PersistentMapMutationError, PersistentMapRejection, PersistentMapSnapshotBorrowedSelection,
    PersistentMapSnapshotCheckpoint, PersistentMapSnapshotDirection, PersistentMapStore,
};
#[cfg(test)]
use crate::VmIdentityDomain;

/// One failure before a selected persistent-term Store version is published.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPersistentTermRejection {
    /// A retained owner or semantic-work allocation was refused.
    Allocation { stage: &'static str },
    /// Exact retained-size arithmetic exceeded the supported host range.
    SystemLimit,
    /// A source belongs to a different VM identity domain.
    ForeignVm,
    /// The table's actual destination publication owner has closed.
    PublicationClosed,
    /// A valid selected source violated the closed Store representation.
    Invariant,
}

impl ResidentPersistentTermRejection {
    /// Whether retrying after memory pressure can make progress.
    #[must_use]
    pub const fn is_allocation(&self) -> bool {
        matches!(self, Self::Allocation { .. })
    }
}

impl From<PersistentMapRejection> for ResidentPersistentTermRejection {
    fn from(rejection: PersistentMapRejection) -> Self {
        match rejection {
            PersistentMapRejection::Storage { stage } => Self::Allocation { stage },
            PersistentMapRejection::CounterOverflow
            | PersistentMapRejection::SemanticWorkspaceLimit { .. } => Self::SystemLimit,
            PersistentMapRejection::PublicationClosed => Self::PublicationClosed,
            PersistentMapRejection::ForeignStoreScope | PersistentMapRejection::ForeignRoot => {
                Self::ForeignVm
            }
            PersistentMapRejection::ExternalIdentityProvenance
            | PersistentMapRejection::InvalidFragmentRoot
            | PersistentMapRejection::InvalidFragmentProjection
            | PersistentMapRejection::InvalidFragmentWord
            | PersistentMapRejection::NonCanonicalSmallInteger
            | PersistentMapRejection::NonCanonicalBoxedInteger
            | PersistentMapRejection::NonFiniteFloat
            | PersistentMapRejection::UnknownCanonicalAtom { .. }
            | PersistentMapRejection::CyclicFragmentGraph
            | PersistentMapRejection::CyclicNestedMapGraph
            | PersistentMapRejection::SharedFragmentCohort { .. }
            | PersistentMapRejection::AliasedIndependentCohorts
            | PersistentMapRejection::DuplicateKey
            | PersistentMapRejection::MissingKey
            | PersistentMapRejection::SemanticPlanIdentityMismatch
            | PersistentMapRejection::SemanticPlanBindingExpired
            | PersistentMapRejection::SemanticContract { .. }
            | PersistentMapRejection::InvalidHamtInvariant { .. } => Self::Invariant,
            #[cfg(test)]
            PersistentMapRejection::FaultInjected(_) => Self::Allocation {
                stage: "persistent-term injected fault",
            },
        }
    }
}

/// Exact rejected lookup source.
#[doc(hidden)]
#[must_use = "a failed persistent-term lookup retains its key owner"]
#[derive(Debug)]
pub struct ResidentPersistentTermLookupFailure {
    key: OwnedTerm,
    rejection: ResidentPersistentTermRejection,
}

impl ResidentPersistentTermLookupFailure {
    /// Consume the failure into the exact key and rejection.
    pub fn into_parts(self) -> (OwnedTerm, ResidentPersistentTermRejection) {
        (self.key, self.rejection)
    }
}

/// Exact rejected mutation sources.
#[doc(hidden)]
#[must_use = "a failed persistent-term mutation retains both source owners"]
#[derive(Debug)]
pub struct ResidentPersistentTermMutationFailure {
    key: OwnedTerm,
    value: OwnedTerm,
    rejection: ResidentPersistentTermRejection,
}

/// Exact rejected two-role persistent-term mutation cohort.
#[doc(hidden)]
#[must_use = "a failed persistent-term cohort mutation retains its exact source cohort"]
pub struct ResidentPersistentTermCohortMutationFailure {
    cohort: OwnedTermCohort,
    rejection: ResidentPersistentTermRejection,
}

impl ResidentPersistentTermCohortMutationFailure {
    /// Consume the failure into the exact cohort and rejection.
    pub fn into_parts(self) -> (OwnedTermCohort, ResidentPersistentTermRejection) {
        (self.cohort, self.rejection)
    }
}

impl ResidentPersistentTermMutationFailure {
    /// Preserve both original inputs after publication storage is refused.
    pub fn allocation_refused(key: OwnedTerm, value: OwnedTerm) -> Self {
        Self {
            key,
            value,
            rejection: retirement_storage_rejection(),
        }
    }

    /// Consume the failure into the exact key, value, and rejection.
    pub fn into_parts(self) -> (OwnedTerm, OwnedTerm, ResidentPersistentTermRejection) {
        (self.key, self.value, self.rejection)
    }
}

/// Exact rejected erase source.
#[doc(hidden)]
#[must_use = "a failed persistent-term erase retains its key owner"]
#[derive(Debug)]
pub struct ResidentPersistentTermEraseFailure {
    key: OwnedTerm,
    rejection: ResidentPersistentTermRejection,
}

impl ResidentPersistentTermEraseFailure {
    /// Preserve the original key after publication storage is refused.
    pub fn allocation_refused(key: OwnedTerm) -> Self {
        Self {
            key,
            rejection: retirement_storage_rejection(),
        }
    }

    /// Consume the failure into the exact key and rejection.
    pub fn into_parts(self) -> (OwnedTerm, ResidentPersistentTermRejection) {
        (self.key, self.rejection)
    }
}

impl ResidentPersistentTermCohortMutationFailure {
    /// Preserve the original input cohort after publication storage is refused.
    pub fn allocation_refused(cohort: OwnedTermCohort) -> Self {
        Self {
            cohort,
            rejection: retirement_storage_rejection(),
        }
    }
}

fn retirement_storage_rejection() -> ResidentPersistentTermRejection {
    ResidentPersistentTermRejection::Allocation {
        stage: "persistent-term retired source queue",
    }
}

/// The original removed entry retained for its actual literal-release pass.
///
/// Physical custody may outlive publication. Only the table's successful final
/// replacement retires the binding; retaining or dropping this entry does not.
#[doc(hidden)]
#[must_use = "a retired persistent value retains its original source until release"]
#[derive(Clone)]
pub struct ResidentPersistentTermRelease {
    key: PersistentRoot,
    source: Arc<PersistentTermValueSource>,
}

impl core::fmt::Debug for ResidentPersistentTermRelease {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("ResidentPersistentTermRelease")
            .field("published", &self.is_published())
            .finish_non_exhaustive()
    }
}

impl ResidentPersistentTermRelease {
    #[cfg(test)]
    pub(super) fn source(&self) -> &Arc<PersistentTermValueSource> {
        &self.source
    }

    pub(super) fn from_entry(
        entry: Arc<crate::otp_hamt::Entry<PersistentRoot, PersistentRoot>>,
    ) -> Option<Self> {
        Self::from_roots(entry.key(), entry.value())
    }

    pub(super) fn from_roots(key: &PersistentRoot, value: &PersistentRoot) -> Option<Self> {
        let source = value.persistent_term_source()?;
        Some(Self {
            key: key.clone(),
            source: Arc::clone(source),
        })
    }

    /// Whether the binding remains eligible for new borrowed publications.
    #[must_use]
    pub fn is_published(&self) -> bool {
        self.source.is_published()
    }

    /// Retire this binding at the table's allocation-complete publication.
    ///
    /// # Panics
    ///
    /// Panics if the same binding is retired more than once.
    pub fn retire(&self) {
        self.source.retire();
    }

    /// Whether this binding can have process-owned immutable references.
    ///
    /// A binding whose complete original area is not qualified retains the
    /// ordinary owning-copy import path and needs no target literal collection.
    #[must_use]
    pub fn requires_literal_collection(&self) -> bool {
        self.source.publication.literal_area_words().is_some()
    }

    /// Borrow the exact immutable source area for this binding.
    #[must_use]
    pub fn area(&self) -> Option<&ResidentLiteralArea> {
        self.source.literal_area()
    }

    /// Return the original sharing-preserving key/value literal area.
    ///
    /// The quantity includes the enclosing pair and all original literal
    /// objects, including those no target process still reaches. `None` means
    /// that this entire binding retains ordinary owning-copy imports. The
    /// source selects this capability once before its original publication.
    ///
    /// # Errors
    /// The cached quantity performs no allocation or source traversal.
    pub fn original_area_words(&self) -> Result<Option<usize>, ResidentPersistentTermRejection> {
        Ok(self.source.publication.literal_area_words())
    }

    /// Retain the original key and value roots for release-size preparation.
    pub fn original_roots(&self) -> (OwnedTerm, OwnedTerm) {
        (
            root_into_owned(self.key.clone()),
            OwnedTerm {
                storage: OwnedTermStorage::PersistentTermValue(Arc::clone(&self.source)),
            },
        )
    }

    /// Move the original release roots out for independent off-loan retirement.
    pub fn into_original_roots(self) -> (OwnedTerm, OwnedTerm) {
        (
            root_into_owned(self.key),
            OwnedTerm {
                storage: OwnedTermStorage::PersistentTermValue(self.source),
            },
        )
    }
}

/// Result of `persistent_term:put_new/2` against one immutable version.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPersistentTermPutNewOutcome {
    /// An insertion or replacement prepared a new version.
    Inserted,
    /// The key already held an exactly equal value.
    AlreadyPresentSame,
    /// The key already held a different value.
    AlreadyPresentDifferent,
}

/// One unpublished persistent-term mutation result.
#[doc(hidden)]
#[must_use = "the prepared Store version must be published or retired"]
pub struct ResidentPersistentTermMutation {
    version: Option<ResidentPersistentTermStoreVersion>,
    outcome: ResidentPersistentTermPutNewOutcome,
    release: Option<ResidentPersistentTermRelease>,
    candidate_area: Option<ResidentLiteralArea>,
    unused_inputs: Option<[OwnedTerm; 2]>,
    unused_key: Option<OwnedTerm>,
    superseded_inputs: Option<[OwnedTerm; 2]>,
}

impl ResidentPersistentTermMutation {
    /// The exact semantic outcome of the operation.
    #[must_use]
    pub const fn outcome(&self) -> ResidentPersistentTermPutNewOutcome {
        self.outcome
    }

    /// Borrow the new binding's source area before the table publishes this
    /// candidate version.
    #[must_use]
    pub fn candidate_literal_area(&self) -> Option<&ResidentLiteralArea> {
        self.candidate_area.as_ref()
    }

    /// Withdraw candidate roles left unused by comparison or normalization.
    ///
    /// The table takes these before consuming the result and retires each
    /// outside its publication loan. Ordinary standalone consumers may drop
    /// the complete mutation result normally.
    #[doc(hidden)]
    #[must_use = "unused owners retire outside the publication lock"]
    pub fn take_unused_inputs(&mut self) -> impl Iterator<Item = OwnedTerm> + use<> {
        self.superseded_inputs
            .take()
            .into_iter()
            .flatten()
            .chain(self.unused_inputs.take().into_iter().flatten())
            .chain(self.unused_key.take())
    }

    /// Consume a changing mutation into its unpublished Store version.
    #[must_use]
    pub fn into_version(self) -> Option<ResidentPersistentTermStoreVersion> {
        self.version
    }

    /// Consume the unpublished replacement and its original removed entry.
    pub fn into_parts(
        self,
    ) -> (
        Option<ResidentPersistentTermStoreVersion>,
        Option<ResidentPersistentTermRelease>,
    ) {
        (self.version, self.release)
    }
}

/// One unpublished erase result.
#[doc(hidden)]
#[must_use = "the prepared Store version must be published or retired"]
pub struct ResidentPersistentTermErase {
    version: ResidentPersistentTermStoreVersion,
    removed: bool,
    release: Option<ResidentPersistentTermRelease>,
    unused_key: Option<OwnedTerm>,
}

impl ResidentPersistentTermErase {
    /// Withdraw the original query key for retirement outside a table loan.
    #[doc(hidden)]
    #[must_use]
    pub fn take_unused_key(&mut self) -> Option<OwnedTerm> {
        self.unused_key.take()
    }

    /// Whether the exact key was present.
    #[must_use]
    pub const fn removed(&self) -> bool {
        self.removed
    }

    /// Consume the result into its unpublished Store version.
    pub fn into_version(self) -> ResidentPersistentTermStoreVersion {
        self.version
    }

    /// Consume the unpublished replacement and its original removed entry.
    pub fn into_parts(
        self,
    ) -> (
        ResidentPersistentTermStoreVersion,
        Option<ResidentPersistentTermRelease>,
    ) {
        (self.version, self.release)
    }
}

/// One immutable, process-independent selected persistent-term table version.
#[doc(hidden)]
#[must_use = "a persistent-term Store version owns every retained table root"]
pub struct ResidentPersistentTermStoreVersion {
    store: PersistentMapStore,
    publication: super::fragment_lifecycle::FragmentVmDomain,
}

/// Version-bound, one-pair-at-a-time selected persistent-term snapshot.
///
/// The cursor owns an immutable Store version, so a later table publication
/// cannot invalidate its physical checkpoint. Each successful step clones only
/// the two selected owner edges and advances only after both are validated.
#[doc(hidden)]
#[must_use = "a persistent-term snapshot retains its immutable Store version"]
pub struct ResidentPersistentTermSnapshot {
    version: ResidentPersistentTermStoreVersion,
    checkpoint: PersistentMapSnapshotCheckpoint,
}

/// One bounded physical snapshot step.
#[doc(hidden)]
pub enum ResidentPersistentTermSnapshotStep {
    /// The immutable version has no remaining association.
    End,
    /// One exact key-value owner pair and whether another pair remains.
    Pair {
        key: OwnedTerm,
        value: OwnedTerm,
        has_more: bool,
    },
}

/// Progress from one work-bounded selected `persistent_term:info/0` scan.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPersistentTermInfoProgress {
    /// More snapshot or term-projection work remains.
    Pending { work_charged: usize },
    /// The current owned-term visitor needs a larger host-only work stack.
    NeedCapacity {
        work_charged: usize,
        required: usize,
    },
    /// The immutable snapshot has been measured completely.
    Ready {
        count: usize,
        memory_bytes: u64,
        work_charged: usize,
    },
}

/// Version-bound, reduction-sized selected `persistent_term:info/0` scan.
#[doc(hidden)]
#[must_use = "an info cursor retains its immutable Store snapshot"]
pub struct ResidentPersistentTermInfoCursor {
    snapshot: ResidentPersistentTermSnapshot,
    current: Option<OwnedTermVisitCursor>,
    pending_value: Option<OwnedTerm>,
    memory_words: u64,
    complete: bool,
}

#[derive(Default)]
struct PersistentTermWordMeter {
    words: u64,
}

impl PersistentTermWordMeter {
    fn add(&mut self, words: usize) -> Result<(), ()> {
        self.words = self
            .words
            .checked_add(u64::try_from(words).map_err(|_| ())?)
            .ok_or(())?;
        Ok(())
    }
}

impl OwnedTermBoundedVisitor for PersistentTermWordMeter {
    type Error = ();

    fn wants_binary_chunk_contents(&self) -> bool {
        false
    }

    fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
        match event {
            OwnedTermBoundedVisitEvent::Small(_)
            | OwnedTermBoundedVisitEvent::Atom(_)
            | OwnedTermBoundedVisitEvent::Nil
            | OwnedTermBoundedVisitEvent::Port(_)
            | OwnedTermBoundedVisitEvent::Pid(_)
            | OwnedTermBoundedVisitEvent::BigIntLimb(_)
            | OwnedTermBoundedVisitEvent::EndBigInt
            | OwnedTermBoundedVisitEvent::BinaryChunk { .. }
            | OwnedTermBoundedVisitEvent::EndBinary
            | OwnedTermBoundedVisitEvent::NativeRecordField { .. }
            | OwnedTermBoundedVisitEvent::NativeRecordValue { .. }
            | OwnedTermBoundedVisitEvent::End => {}
            // Count the Fragment shell and retained erased handle, not the
            // arbitrary Rust payload behind that handle.
            OwnedTermBoundedVisitEvent::Resource => {
                self.add(2 + size_of::<crate::ResourceRef>().div_ceil(size_of::<usize>()))?
            }
            OwnedTermBoundedVisitEvent::Float(_) => self.add(3)?,
            OwnedTermBoundedVisitEvent::BeginBigInt { limb_count, .. } => {
                self.add(2usize.checked_add(limb_count).ok_or(())?)?
            }
            OwnedTermBoundedVisitEvent::Reference(_) => self.add(5)?,
            OwnedTermBoundedVisitEvent::BeginBinary { bit_len, .. } => {
                let bytes = usize::try_from(bit_len.div_ceil(8)).map_err(|_| ())?;
                self.add(
                    3usize
                        .checked_add(bytes.div_ceil(size_of::<usize>()))
                        .ok_or(())?,
                )?;
            }
            OwnedTermBoundedVisitEvent::BeginTuple { arity: 0 } => {}
            OwnedTermBoundedVisitEvent::BeginTuple { arity } => {
                self.add(1usize.checked_add(arity).ok_or(())?)?
            }
            OwnedTermBoundedVisitEvent::BeginCons => self.add(2)?,
            OwnedTermBoundedVisitEvent::BeginMap { pair_count } => self.add(
                4usize
                    .checked_add(pair_count.checked_mul(2).ok_or(())?)
                    .ok_or(())?,
            )?,
            OwnedTermBoundedVisitEvent::BeginFun(header) => {
                self.add(10usize.checked_add(header.env_len).ok_or(())?)?
            }
            OwnedTermBoundedVisitEvent::BeginNativeRecord { field_count, .. } => {
                self.add(2usize.checked_add(field_count).ok_or(())?)?
            }
        }
        Ok(())
    }
}

impl ResidentPersistentTermInfoCursor {
    /// Grow only the active semantic visitor's work stack between slices.
    ///
    /// # Errors
    ///
    /// Returns an allocation rejection if the work stack cannot grow, or an
    /// invariant rejection if no active visitor accepts the requested capacity.
    pub fn reserve_work_capacity(
        &mut self,
        required: usize,
    ) -> Result<(), ResidentPersistentTermRejection> {
        self.current
            .as_mut()
            .ok_or(ResidentPersistentTermRejection::Invariant)?
            .reserve_work_capacity(required)
            .map_err(|rejection| match rejection {
                OwnedTermVisitCursorCapacityRejection::Storage => {
                    ResidentPersistentTermRejection::Allocation {
                        stage: "persistent-term info cursor",
                    }
                }
                OwnedTermVisitCursorCapacityRejection::CapacityShrink
                | OwnedTermVisitCursorCapacityRejection::Terminal => {
                    ResidentPersistentTermRejection::Invariant
                }
            })
    }

    /// Advance bounded snapshot and term measurement work.
    ///
    /// # Errors
    ///
    /// Returns an allocation rejection when snapshot or visitor preparation fails,
    /// a system-limit rejection on measurement overflow, or an invariant
    /// rejection for a zero budget, a completed cursor, or invalid traversal.
    ///
    /// # Panics
    ///
    /// Panics if an internal traversal transition loses its active term visitor.
    pub fn resume(
        &mut self,
        work_budget: usize,
    ) -> Result<ResidentPersistentTermInfoProgress, ResidentPersistentTermRejection> {
        if self.complete || work_budget == 0 {
            return Err(ResidentPersistentTermRejection::Invariant);
        }
        let mut charged = 0usize;
        while charged < work_budget {
            if self.current.is_none() {
                if let Some(value) = self.pending_value.take() {
                    self.current = Some(OwnedTermVisitCursor::new_for_memory_measurement(value));
                } else {
                    match self.snapshot.next()? {
                        ResidentPersistentTermSnapshotStep::End => {
                            self.complete = true;
                            let memory_bytes =
                                self.memory_words
                                    .checked_mul(u64::try_from(size_of::<usize>()).map_err(
                                        |_| ResidentPersistentTermRejection::SystemLimit,
                                    )?)
                                    .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
                            return Ok(ResidentPersistentTermInfoProgress::Ready {
                                count: self.snapshot.len(),
                                memory_bytes,
                                work_charged: charged,
                            });
                        }
                        ResidentPersistentTermSnapshotStep::Pair { key, value, .. } => {
                            // OTP's literal area has two owner words and a
                            // three-word enclosing key/value tuple.
                            self.memory_words = self
                                .memory_words
                                .checked_add(5)
                                .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
                            self.current =
                                Some(OwnedTermVisitCursor::new_for_memory_measurement(key));
                            self.pending_value = Some(value);
                            charged += 1;
                            if charged == work_budget {
                                break;
                            }
                        }
                    }
                }
            }
            let mut meter = PersistentTermWordMeter::default();
            let remaining = work_budget - charged;
            let progress = self
                .current
                .as_mut()
                .expect("an info term is active")
                .resume(&mut meter, remaining)
                .map_err(|failure| match failure.rejection {
                    OwnedTermVisitCursorRejection::Storage => {
                        ResidentPersistentTermRejection::Allocation {
                            stage: "persistent-term info traversal",
                        }
                    }
                    OwnedTermVisitCursorRejection::Visitor(()) => {
                        ResidentPersistentTermRejection::SystemLimit
                    }
                    OwnedTermVisitCursorRejection::EmptyWorkBudget
                    | OwnedTermVisitCursorRejection::Projection
                    | OwnedTermVisitCursorRejection::Resource
                    | OwnedTermVisitCursorRejection::PrivateTerm
                    | OwnedTermVisitCursorRejection::MagicReferenceSave(_)
                    | OwnedTermVisitCursorRejection::Terminal => {
                        ResidentPersistentTermRejection::Invariant
                    }
                })?;
            self.memory_words = self
                .memory_words
                .checked_add(meter.words)
                .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
            match progress {
                OwnedTermVisitCursorProgress::Pending { work_charged } => {
                    charged = charged
                        .checked_add(work_charged)
                        .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
                }
                OwnedTermVisitCursorProgress::NeedCapacity {
                    work_charged,
                    required,
                } => {
                    charged = charged
                        .checked_add(work_charged)
                        .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
                    return Ok(ResidentPersistentTermInfoProgress::NeedCapacity {
                        work_charged: charged,
                        required,
                    });
                }
                OwnedTermVisitCursorProgress::Ready { work_charged } => {
                    charged = charged
                        .checked_add(work_charged)
                        .ok_or(ResidentPersistentTermRejection::SystemLimit)?;
                    drop(self.current.take());
                }
            }
        }
        Ok(ResidentPersistentTermInfoProgress::Pending {
            work_charged: charged,
        })
    }
}

impl ResidentPersistentTermSnapshot {
    /// Exact number of entries retained by this immutable version.
    #[must_use]
    pub fn len(&self) -> usize {
        self.version.len()
    }

    /// Whether the retained version contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.version.is_empty()
    }

    /// Advance by at most one physical Store association.
    ///
    /// # Errors
    ///
    /// Returns a rejection if association selection or conversion to independent
    /// owners fails. The checkpoint advances only after both owners are ready.
    #[allow(
        clippy::should_implement_trait,
        reason = "the bounded snapshot step is fallible and retains its checkpoint on failure"
    )]
    pub fn next(
        &mut self,
    ) -> Result<ResidentPersistentTermSnapshotStep, ResidentPersistentTermRejection> {
        let selection = self
            .version
            .store
            .representation_snapshot_borrowed_entry(
                self.checkpoint,
                PersistentMapSnapshotDirection::Forward,
            )
            .map_err(ResidentPersistentTermRejection::from)?;
        match selection {
            PersistentMapSnapshotBorrowedSelection::End { .. } => {
                Ok(ResidentPersistentTermSnapshotStep::End)
            }
            PersistentMapSnapshotBorrowedSelection::Selected {
                key,
                value,
                next_checkpoint,
                has_more,
                ..
            } => {
                let key = root_into_owned(key.clone());
                let value = root_into_owned(value.clone());
                self.checkpoint = next_checkpoint;
                Ok(ResidentPersistentTermSnapshotStep::Pair {
                    key,
                    value,
                    has_more,
                })
            }
        }
    }
}

impl Clone for ResidentPersistentTermStoreVersion {
    fn clone(&self) -> Self {
        Self {
            store: self.store.persistent_term_clone_version(),
            publication: self.publication.clone(),
        }
    }
}

impl ResidentPersistentTermStoreVersion {
    /// Create empty storage using an existing VM publication capability.
    ///
    /// Closing the capability's owner prevents later publication without
    /// invalidating retained reads or extending scheduler lifetime.
    pub fn new(publication: super::fragment_lifecycle::FragmentVmDomain) -> Self {
        Self {
            store: PersistentMapStore::new_dynamic(publication.vm_identity_domain()),
            publication,
        }
    }

    /// Prepare an empty version retaining this exact publication capability.
    #[doc(hidden)]
    pub fn empty_version(&self) -> Self {
        Self::new(self.publication.clone())
    }

    /// Number of entries in this immutable version.
    #[must_use]
    pub fn len(&self) -> usize {
        self.store.len()
    }

    /// Whether the version contains no entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Retain this exact immutable version for bounded physical traversal.
    pub fn begin_snapshot(self) -> ResidentPersistentTermSnapshot {
        ResidentPersistentTermSnapshot {
            version: self,
            checkpoint: PersistentMapSnapshotCheckpoint::Initial,
        }
    }

    /// Retain this exact immutable version for bounded `info/0` measurement.
    pub fn begin_info(self) -> ResidentPersistentTermInfoCursor {
        ResidentPersistentTermInfoCursor {
            snapshot: self.begin_snapshot(),
            current: None,
            pending_value: None,
            memory_words: 0,
            complete: false,
        }
    }

    /// Consume one independent key owner and clone the matching value owner.
    ///
    /// # Errors
    ///
    /// Returns the unchanged key owner when lookup or value-owner preparation
    /// fails.
    pub fn lookup(
        &self,
        key: OwnedTerm,
    ) -> Result<Option<OwnedTerm>, ResidentPersistentTermLookupFailure> {
        let key = owned_into_root(key);
        let selected = self.store.lookup_root_checked(&key);
        match selected {
            Ok(selected) => Ok(selected.map(root_into_owned)),
            Err(rejection) => Err(ResidentPersistentTermLookupFailure {
                key: root_into_owned(key),
                rejection: rejection.into(),
            }),
        }
    }

    /// Prepare one point update, retaining the original exactly equal value.
    ///
    /// An exactly equal candidate returns no replacement version, matching
    /// OTP's persistent-term EQ check before literal-area replacement.
    ///
    /// # Errors
    ///
    /// Returns both candidate owners when comparison or replacement preparation
    /// fails. This version remains unchanged.
    pub fn put(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<ResidentPersistentTermMutation, ResidentPersistentTermMutationFailure> {
        self.put_if_changed(key, value)
    }

    /// Prepare one last-wins point update from an exact key-value cohort.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. Its
    /// roots may share one qualified Fragment backing because the caller
    /// promises that both roles remain one persistent-term lifetime unit. The
    /// returned mutation remains unpublished. An exactly equal value keeps
    /// the original entry and returns no replacement version.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when its shape, provenance, semantics, or replacement
    /// preparation is rejected. This Store version remains unchanged.
    pub fn put_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<ResidentPersistentTermMutation, ResidentPersistentTermCohortMutationFailure> {
        let (key, value, storage) = persistent_term_cohort_pair(cohort)?;
        let comparison = {
            let key = key.clone_persistent_root_for_semantics();
            let value = value.clone_persistent_root_for_semantics();
            self.store
                .persistent_term_cohort_value_equals(&key, &value, &self.publication)
        };
        match comparison {
            Ok(Some(true)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentSame,
                release: None,
                candidate_area: None,
            }),
            Ok(Some(false) | None) => {
                let (key, value) = (owned_into_root(key), owned_into_root(value));
                match self
                    .store
                    .persistent_term_put_cohort(key, value, &self.publication)
                {
                    Ok(mut mutation) => {
                        let candidate_area = mutation.take_candidate_literal_area();
                        let release = mutation.take_persistent_release();
                        let (store, unused, unused_key, superseded) = (
                            mutation.store,
                            mutation.unused,
                            mutation.unused_key,
                            mutation.superseded_inputs,
                        );
                        Ok(ResidentPersistentTermMutation {
                            version: Some(Self {
                                store,
                                publication: self.publication.clone(),
                            }),
                            unused_inputs: unused
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            unused_key: unused_key.map(root_into_owned),
                            superseded_inputs: superseded
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            outcome: ResidentPersistentTermPutNewOutcome::Inserted,
                            release,
                            candidate_area,
                        })
                    }
                    Err(failure) => Err(cohort_mutation_failure(failure, storage)),
                }
            }
            Err(rejection) => Err(cohort_owners_failure(key, value, storage, rejection.into())),
        }
    }

    /// Prepare a last-wins update only when the current value is not exactly
    /// equal to the candidate value.
    ///
    /// An exact match returns a mutation without a replacement version. An
    /// absent key or different value returns one unpublished replacement
    /// version. Every failure returns the exact candidate owners.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermMutationFailure`] when comparison or
    /// preparation cannot complete. The failure owns the unchanged candidate
    /// key and value.
    pub fn put_if_changed(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<ResidentPersistentTermMutation, ResidentPersistentTermMutationFailure> {
        let comparison = {
            let key = key.clone_persistent_root_for_semantics();
            let value = value.clone_persistent_root_for_semantics();
            self.store.persistent_term_value_equals(&key, &value)
        };
        match comparison {
            Ok(Some(true)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentSame,
                release: None,
                candidate_area: None,
            }),
            Ok(Some(false) | None) => {
                let (key, value) = (owned_into_root(key), owned_into_root(value));
                match self
                    .store
                    .persistent_term_put_with_release(key, value, &self.publication)
                {
                    Ok(mut mutation) => {
                        let candidate_area = mutation.take_candidate_literal_area();
                        let release = mutation.take_persistent_release();
                        let (store, unused, unused_key, superseded) = (
                            mutation.store,
                            mutation.unused,
                            mutation.unused_key,
                            mutation.superseded_inputs,
                        );
                        Ok(ResidentPersistentTermMutation {
                            version: Some(Self {
                                store,
                                publication: self.publication.clone(),
                            }),
                            unused_inputs: unused
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            unused_key: unused_key.map(root_into_owned),
                            superseded_inputs: superseded
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            outcome: ResidentPersistentTermPutNewOutcome::Inserted,
                            release,
                            candidate_area,
                        })
                    }
                    Err(failure) => Err(mutation_failure(failure)),
                }
            }
            Err(rejection) => Err(ResidentPersistentTermMutationFailure {
                key,
                value,
                rejection: rejection.into(),
            }),
        }
    }

    /// Prepare one atomic insert-if-absent update without publishing it.
    ///
    /// # Errors
    ///
    /// Returns both candidate owners when comparison or insertion preparation
    /// fails. This version remains unchanged.
    pub fn put_new(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<ResidentPersistentTermMutation, ResidentPersistentTermMutationFailure> {
        let comparison = {
            let key = key.clone_persistent_root_for_semantics();
            let value = value.clone_persistent_root_for_semantics();
            self.store.persistent_term_value_equals(&key, &value)
        };
        match comparison {
            Ok(Some(true)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentSame,
                release: None,
                candidate_area: None,
            }),
            Ok(Some(false)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent,
                release: None,
                candidate_area: None,
            }),
            Ok(None) => {
                let (key, value) = (owned_into_root(key), owned_into_root(value));
                match self
                    .store
                    .persistent_term_put_with_release(key, value, &self.publication)
                {
                    Ok(mut mutation) => {
                        let candidate_area = mutation.take_candidate_literal_area();
                        let release = mutation.take_persistent_release();
                        let (store, unused, unused_key, superseded) = (
                            mutation.store,
                            mutation.unused,
                            mutation.unused_key,
                            mutation.superseded_inputs,
                        );
                        Ok(ResidentPersistentTermMutation {
                            version: Some(Self {
                                store,
                                publication: self.publication.clone(),
                            }),
                            unused_inputs: unused
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            unused_key: unused_key.map(root_into_owned),
                            superseded_inputs: superseded
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            outcome: ResidentPersistentTermPutNewOutcome::Inserted,
                            release,
                            candidate_area,
                        })
                    }
                    Err(failure) => Err(mutation_failure(failure)),
                }
            }
            Err(rejection) => Err(ResidentPersistentTermMutationFailure {
                key,
                value,
                rejection: rejection.into(),
            }),
        }
    }

    /// Prepare one atomic insert-if-absent update from an exact pair cohort.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. Its
    /// roots may share one qualified Fragment backing as one persistent-term
    /// lifetime unit. An existing exact value prepares no replacement version;
    /// an existing different value likewise leaves this version unchanged.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when its shape, provenance, semantics, or insertion preparation
    /// is rejected. This Store version remains unchanged.
    pub fn put_new_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<ResidentPersistentTermMutation, ResidentPersistentTermCohortMutationFailure> {
        let (key, value, storage) = persistent_term_cohort_pair(cohort)?;
        let comparison = {
            let key = key.clone_persistent_root_for_semantics();
            let value = value.clone_persistent_root_for_semantics();
            self.store
                .persistent_term_cohort_value_equals(&key, &value, &self.publication)
        };
        match comparison {
            Ok(Some(true)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentSame,
                release: None,
                candidate_area: None,
            }),
            Ok(Some(false)) => Ok(ResidentPersistentTermMutation {
                version: None,
                unused_inputs: Some([key, value]),
                unused_key: None,
                superseded_inputs: None,
                outcome: ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent,
                release: None,
                candidate_area: None,
            }),
            Ok(None) => {
                let (key, value) = (owned_into_root(key), owned_into_root(value));
                match self
                    .store
                    .persistent_term_put_cohort(key, value, &self.publication)
                {
                    Ok(mut mutation) => {
                        let candidate_area = mutation.take_candidate_literal_area();
                        let release = mutation.take_persistent_release();
                        let (store, unused, unused_key, superseded) = (
                            mutation.store,
                            mutation.unused,
                            mutation.unused_key,
                            mutation.superseded_inputs,
                        );
                        Ok(ResidentPersistentTermMutation {
                            version: Some(Self {
                                store,
                                publication: self.publication.clone(),
                            }),
                            unused_inputs: unused
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            unused_key: unused_key.map(root_into_owned),
                            superseded_inputs: superseded
                                .map(|(key, value)| [root_into_owned(key), root_into_owned(value)]),
                            outcome: ResidentPersistentTermPutNewOutcome::Inserted,
                            release,
                            candidate_area,
                        })
                    }
                    Err(failure) => Err(cohort_mutation_failure(failure, storage)),
                }
            }
            Err(rejection) => Err(cohort_owners_failure(key, value, storage, rejection.into())),
        }
    }

    /// Prepare one exact-key erase without publishing it.
    ///
    /// # Errors
    ///
    /// Returns the unchanged key owner when lookup or removal preparation fails.
    pub fn erase(
        &self,
        key: OwnedTerm,
    ) -> Result<ResidentPersistentTermErase, ResidentPersistentTermEraseFailure> {
        let key = owned_into_root(key);
        match self.store.persistent_term_remove(&key) {
            Ok((store, removed, release)) => Ok(ResidentPersistentTermErase {
                version: Self {
                    store,
                    publication: self.publication.clone(),
                },
                removed,
                release,
                unused_key: Some(root_into_owned(key)),
            }),
            Err(rejection) => Err(ResidentPersistentTermEraseFailure {
                key: root_into_owned(key),
                rejection: rejection.into(),
            }),
        }
    }

    /// Retain the original compound entries before a bulk table publication.
    ///
    /// # Errors
    ///
    /// Returns the original allocation rejection without retiring any binding.
    pub fn prepare_all_releases(
        &self,
    ) -> Result<Vec<ResidentPersistentTermRelease>, ResidentPersistentTermRejection> {
        self.store
            .persistent_term_all_releases()
            .map_err(ResidentPersistentTermRejection::from)
    }

    /// Clone one coherent owner snapshot from this immutable version.
    ///
    /// # Errors
    ///
    /// Returns a rejection if snapshot storage or independent owner preparation
    /// fails.
    pub fn snapshot(&self) -> Result<Vec<(OwnedTerm, OwnedTerm)>, ResidentPersistentTermRejection> {
        let mut snapshot = self.clone().begin_snapshot();
        let mut owned = Vec::new();
        owned.try_reserve_exact(self.len()).map_err(|_| {
            ResidentPersistentTermRejection::Allocation {
                stage: "persistent-term snapshot owners",
            }
        })?;
        loop {
            match snapshot.next()? {
                ResidentPersistentTermSnapshotStep::End => break,
                ResidentPersistentTermSnapshotStep::Pair { key, value, .. } => {
                    owned.push((key, value));
                }
            }
        }
        Ok(owned)
    }

    /// Return the selected Store's complete known retained byte estimate.
    ///
    /// # Errors
    ///
    /// Returns a rejection if traversal fails or the retained-byte estimate
    /// exceeds its representable limit.
    pub fn memory_bytes(&self) -> Result<u64, ResidentPersistentTermRejection> {
        self.store
            .persistent_term_memory_bytes()
            .map_err(ResidentPersistentTermRejection::from)
    }

    /// Borrow candidates under one exact key hash without cloning `Arc` roots.
    ///
    /// # Errors
    /// Returns a typed rejection if HAMT candidate navigation fails.
    #[doc(hidden)]
    pub fn with_borrowed_candidates<R>(
        &self,
        exact_hash: u64,
        visit: impl FnOnce(ResidentPersistentTermBorrowedCandidates<'_>) -> R,
    ) -> Result<R, ResidentPersistentTermRejection> {
        let candidates = self
            .store
            .borrowed_candidates(crate::otp_hamt::MapKeyHash64::from_raw(exact_hash))
            .map_err(ResidentPersistentTermRejection::from)?;
        Ok(visit(ResidentPersistentTermBorrowedCandidates {
            candidates,
        }))
    }
}

/// Borrowed immutable persistent-term candidates under one exact key hash.
#[doc(hidden)]
pub struct ResidentPersistentTermBorrowedCandidates<'a> {
    candidates: crate::otp_hamt::OtpHamtBorrowedCandidates<'a, PersistentRoot, PersistentRoot>,
}

impl ResidentPersistentTermBorrowedCandidates<'_> {
    /// Number of same-hash candidates in this borrowed HAMT leaf.
    #[must_use]
    pub fn len(&self) -> usize {
        self.candidates.len()
    }

    /// Whether this borrowed HAMT leaf has no candidate entries.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.candidates.len() == 0
    }

    /// Compare candidate `index`'s key against a qualified immediate `probe_word`
    /// (`Small`, `Atom`, `Nil`, `EmptyTuple`) without opening `RegionSetTermRef`.
    #[doc(hidden)]
    #[inline]
    pub fn compare_candidate_immediate_key(
        &self,
        index: usize,
        probe_word: crate::ExecutionWord,
        mut resolve_atom: impl FnMut(&erly_symbols::Atom) -> Option<crate::AtomIndex>,
    ) -> Result<Option<(bool, usize)>, ResidentPersistentTermRejection> {
        let Some(candidate) = self.candidates.get(index) else {
            return Ok(None);
        };
        super::persistent_map::compare_persistent_root_immediate_key(
            candidate.key(),
            probe_word,
            |atom, pidx| Ok(resolve_atom(atom).is_some_and(|resolved| resolved.index() == pidx)),
        )
        .map_err(|()| ResidentPersistentTermRejection::Invariant)
    }

    /// Compare candidate `index`'s key against `probe_key` with exact BEAM
    /// equality (`=:=`) within `max_work` units, using `resolve_atom` to map
    /// portable inline atoms into this VM's `AtomIndex` space without mutating
    /// any atom table.
    ///
    /// # Errors
    /// Returns `ResidentPersistentTermRejection::Invariant` on corrupt root state.
    pub fn compare_candidate_key_bounded(
        &self,
        index: usize,
        probe_key: &crate::RegionSetTermRef<'_>,
        mut resolve_atom: impl FnMut(&erly_symbols::Atom) -> Option<crate::AtomIndex>,
        max_work: usize,
    ) -> Result<Option<(bool, usize)>, ResidentPersistentTermRejection> {
        if max_work == 0 {
            return Ok(None);
        }
        let Some(candidate) = self.candidates.get(index) else {
            return Ok(None);
        };
        super::persistent_map::compare_persistent_root_key_bounded(
            candidate.key(),
            probe_key,
            |atom, pidx| Ok(resolve_atom(atom).is_some_and(|resolved| resolved.index() == pidx)),
            max_work,
        )
        .map_err(|()| ResidentPersistentTermRejection::Invariant)
    }

    /// Materialize candidate `index`'s value as an `ExecutionWord` without
    /// allocating when inline or already bound as a `ResidentLiteralArea` in
    /// `segment`. Returns `Ok(None)` when a compound value's literal area is
    /// not yet bound in `segment`, letting the caller fall back once to
    /// `ResidentPersistentTermHolder`.
    ///
    /// # Errors
    /// Returns `ResidentPersistentTermRejection::Invariant` on invalid entry index
    /// or malformed persisted value state.
    pub fn materialize_candidate_value(
        &self,
        index: usize,
        segment: &crate::RegionSetSegment<'_>,
        mut resolve_atom: impl FnMut(&erly_symbols::Atom) -> Option<crate::AtomIndex>,
    ) -> Result<Option<crate::ExecutionWord>, ResidentPersistentTermRejection> {
        use super::persistent_map::PersistentRootProjection;

        let candidate = self
            .candidates
            .get(index)
            .ok_or(ResidentPersistentTermRejection::Invariant)?;
        match candidate
            .value()
            .project()
            .map_err(|_| ResidentPersistentTermRejection::Invariant)?
        {
            PersistentRootProjection::Inline(imm) => {
                if let Some(value) = imm.as_small() {
                    Ok(crate::ExecutionWord::small(value).ok())
                } else if let Some(atom) = imm.as_atom() {
                    Ok(resolve_atom(atom)
                        .and_then(|idx| crate::ExecutionWord::atom(idx.index()).ok()))
                } else if imm.is_nil() {
                    Ok(Some(crate::ExecutionWord::nil()))
                } else if imm.is_empty_tuple() {
                    Ok(Some(crate::ExecutionWord::empty_tuple()))
                } else {
                    Ok(None)
                }
            }
            PersistentRootProjection::Fragment { resolved, .. } => {
                let Some(source) = candidate.value().persistent_term_source() else {
                    return Ok(None);
                };
                if !source.is_published() {
                    return Ok(None);
                }
                let Some(area) = source.publication.literal_area_for_admission() else {
                    return Ok(None);
                };
                if !area.contains_public_root(resolved) {
                    return Ok(None);
                }
                let Some(slot) = segment.bound_literal_area_slot(area) else {
                    return Ok(None);
                };
                Ok(area.external_word_for_root(slot, resolved))
            }
            PersistentRootProjection::NestedMap => Ok(None),
        }
    }
}

fn owned_into_root(owned: OwnedTerm) -> PersistentRoot {
    match owned.storage {
        OwnedTermStorage::Inline(immediate) => PersistentRoot::inline(immediate),
        OwnedTermStorage::FragmentRoot(root) => PersistentRoot::from_module_literal_fragment(root),
        OwnedTermStorage::PersistentTermValue(source) => {
            PersistentRoot::from_persistent_term_source(source)
        }
        OwnedTermStorage::PersistentMap(edge) => PersistentRoot::from_nested_store_edge(edge),
    }
}

pub(super) struct PreparedPersistentBindingInputs {
    pub(super) key: PersistentRoot,
    pub(super) value: PersistentRoot,
    pub(super) area: Option<ResidentLiteralArea>,
    pub(super) superseded_inputs: Option<(PersistentRoot, PersistentRoot)>,
}

/// The Store's original independent/cohort admission runs before this
/// ownership handoff. Only then may the new source retain internal backing
/// edges in its immutable forest. Generic map inserts never use this path.
#[allow(
    clippy::result_large_err,
    reason = "refusal returns both original input owners"
)]
pub(super) fn prepare_persistent_binding_inputs(
    publication: &crate::FragmentVmDomain,
    key: PersistentRoot,
    value: PersistentRoot,
) -> Result<PreparedPersistentBindingInputs, PersistentMapMutationError> {
    if let Err(rejection) = publication.validate_detach_publication() {
        let cause = match rejection {
            super::fragment_lifecycle::FragmentBuildRejection::DomainClosed
            | super::fragment_lifecycle::FragmentBuildRejection::VmTerminal => {
                PersistentMapRejection::PublicationClosed
            }
            _ => PersistentMapRejection::InvalidFragmentProjection,
        };
        return Err(PersistentMapMutationError::from_inputs(cause, key, value));
    }
    let original_forest =
        match super::persistent_map_store::PersistentSemanticForest::from_persistent_binding_roots(
            key.clone(),
            value.clone(),
        ) {
            Ok(forest) => forest,
            Err(cause) => return Err(PersistentMapMutationError::from_inputs(cause, key, value)),
        };
    let literal_area_words =
        match super::persistent_map_store::persistent_literal_area_words(&original_forest) {
            Ok(words) => words,
            Err(cause) => return Err(PersistentMapMutationError::from_inputs(cause, key, value)),
        };
    let prepare_area = literal_area_words.is_some() && value.as_inline().is_none();
    let copied = match super::region_set::copy_persistent_binding_original_roots(
        publication,
        &key,
        &value,
        prepare_area,
    ) {
        Ok(copied) => copied,
        Err(cause) => return Err(PersistentMapMutationError::from_inputs(cause, key, value)),
    };
    let (key, value, mut superseded_inputs) = match copied {
        Some((next_key, next_value)) => (next_key, next_value, Some((key, value))),
        None => (key, value, None),
    };
    // Even an immediate value requires inherited literals in its key to be
    // copied first. It then needs no value source or process release epoch.
    if value.as_inline().is_some() {
        return Ok(PreparedPersistentBindingInputs {
            key,
            value,
            area: None,
            superseded_inputs,
        });
    }
    let (prepared_key, prepared_value) = (key.clone(), value.clone());
    if superseded_inputs.is_none() {
        superseded_inputs = Some((key, value));
    }
    let result = (|| {
        let literal_area_words = literal_area_words
            .map(|words| {
                usize::try_from(words)
                    .ok()
                    .and_then(core::num::NonZeroUsize::new)
                    .ok_or(PersistentMapRejection::CounterOverflow)
            })
            .transpose()?;
        let super::persistent_map::PersistentMapPairRoot::Fragment(root) =
            prepared_value.into_map_pair_root()
        else {
            return Err(PersistentMapRejection::InvalidFragmentProjection);
        };
        let area = if let Some(words) = literal_area_words {
            let mut area_roots = Vec::new();
            area_roots
                .try_reserve_exact(2)
                .map_err(|_| PersistentMapRejection::Storage {
                    stage: "persistent literal source roots",
                })?;
            let mut root_semantic_words = Vec::new();
            root_semantic_words.try_reserve_exact(2).map_err(|_| {
                PersistentMapRejection::Storage {
                    stage: "persistent literal root sizes",
                }
            })?;
            if let Some(key_root) = prepared_key.fragment_root() {
                area_roots.push(key_root.clone());
                root_semantic_words.push(
                    super::persistent_map_store::module_literal_root_words(&original_forest, 0)?
                        .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
                );
            }
            area_roots.push(root.clone());
            root_semantic_words.push(
                super::persistent_map_store::module_literal_root_words(&original_forest, 1)?
                    .ok_or(PersistentMapRejection::InvalidFragmentProjection)?,
            );
            Some(
                ResidentLiteralArea::from_roots(
                    area_roots,
                    u64::try_from(words.get())
                        .map_err(|_| PersistentMapRejection::CounterOverflow)?,
                    root_semantic_words.into_boxed_slice(),
                )
                .map_err(persistent_literal_area_build_rejection)?,
            )
        } else {
            None
        };
        let value = PersistentRoot::from_persistent_term_value(
            root,
            literal_area_words,
            prepared_key.clone(),
            area.clone(),
        );
        debug_assert!(value.has_exclusive_table_value_source());
        Ok((prepared_key, value, area))
    })();
    match result {
        Ok((key, value, area)) => Ok(PreparedPersistentBindingInputs {
            key,
            value,
            area,
            superseded_inputs,
        }),
        Err(cause) => {
            let (key, value) =
                superseded_inputs.expect("prepared binding keeps its original roles");
            Err(PersistentMapMutationError::from_inputs(cause, key, value))
        }
    }
}

fn persistent_literal_area_build_rejection(
    rejection: ResidentLiteralAreaBuildRejection,
) -> PersistentMapRejection {
    match rejection {
        ResidentLiteralAreaBuildRejection::Allocation => PersistentMapRejection::Storage {
            stage: "persistent literal source area",
        },
        ResidentLiteralAreaBuildRejection::EmptyRoots
        | ResidentLiteralAreaBuildRejection::MixedBacking
        | ResidentLiteralAreaBuildRejection::MultipleSegments
        | ResidentLiteralAreaBuildRejection::InvalidRoot => {
            PersistentMapRejection::InvalidFragmentProjection
        }
    }
}

fn persistent_term_cohort_pair(
    cohort: OwnedTermCohort,
) -> Result<(OwnedTerm, OwnedTerm, Vec<OwnedTerm>), ResidentPersistentTermCohortMutationFailure> {
    if cohort.len() != 2 {
        return Err(ResidentPersistentTermCohortMutationFailure {
            cohort,
            rejection: ResidentPersistentTermRejection::Invariant,
        });
    }
    let mut storage = cohort.into_exact_terms();
    let value = storage.pop().expect("a pair cohort retains its value");
    let key = storage.pop().expect("a pair cohort retains its key");
    assert!(storage.is_empty());
    Ok((key, value, storage))
}

fn cohort_owners_failure(
    key: OwnedTerm,
    value: OwnedTerm,
    mut storage: Vec<OwnedTerm>,
    rejection: ResidentPersistentTermRejection,
) -> ResidentPersistentTermCohortMutationFailure {
    storage.push(key);
    storage.push(value);
    let cohort = OwnedTermCohort::from_preallocated(storage)
        .expect("a rejected persistent-term pair retains its exact cohort backing");
    ResidentPersistentTermCohortMutationFailure { cohort, rejection }
}

fn root_into_owned(root: PersistentRoot) -> OwnedTerm {
    root.into_persistent_term_owned()
        .unwrap_or_else(|_| panic!("a persistent-term root is never a nested Store edge"))
}

fn mutation_failure(failure: PersistentMapMutationError) -> ResidentPersistentTermMutationFailure {
    let (rejection, key, value) = failure.into_parts();
    ResidentPersistentTermMutationFailure {
        key: root_into_owned(key),
        value: root_into_owned(value),
        rejection: rejection.into(),
    }
}

fn cohort_mutation_failure(
    failure: PersistentMapMutationError,
    storage: Vec<OwnedTerm>,
) -> ResidentPersistentTermCohortMutationFailure {
    let (rejection, key, value) = failure.into_parts();
    cohort_owners_failure(
        root_into_owned(key),
        root_into_owned(value),
        storage,
        rejection.into(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Weak};

    use super::*;
    use crate::execution_word::persistent_map_store::{PersistentMapFault, arm_fault};
    use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
    use crate::{
        FragmentObjectShape, FragmentRootShape, FragmentVmDomain, FragmentVmOwner, ObjectKind,
        SegmentId, StructuralFragmentSegment, WordCount, WordOffset, execution_word_proof,
    };

    struct TupleFixture {
        _manifest_owner: ExternalManifestVmOwner,
        _manifest_domain: ExternalManifestDomain,
        _fragment_owner: FragmentVmOwner,
        fragment_domain: FragmentVmDomain,
        owned: OwnedTerm,
        backing: Weak<()>,
    }

    fn tuple_fixture(vm: VmIdentityDomain, value: i64) -> TupleFixture {
        tuple_fixture_word(vm, execution_word_proof().fragment_small(value).unwrap())
    }

    fn tuple_fixture_word(vm: VmIdentityDomain, value: crate::FragmentStorageWord) -> TupleFixture {
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let root_offset = WordOffset::new(0).unwrap();
        let words = vec![proof.fragment_header(ObjectKind::Tuple, 1).unwrap(), value];
        let starts = vec![proof.fragment_object_start(root_offset, FragmentObjectShape::Tuple)];
        let segment: StructuralFragmentSegment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(2).unwrap(),
            words,
            starts,
        );
        let roots =
            vec![proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, root_offset)];
        let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
        let drop_probe = Arc::new(());
        let backing = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (storage, _) = candidate.seal().unwrap().into_parts();
        let shared = fragment_domain
            .begin_local(storage, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let mut roots = shared.publish_roots().unwrap().into_roots();
        drop(shared);
        let root = roots.pop().unwrap();
        TupleFixture {
            _manifest_owner: manifest_owner,
            _manifest_domain: manifest_domain,
            _fragment_owner: fragment_owner,
            fragment_domain,
            owned: OwnedTerm {
                storage: OwnedTermStorage::FragmentRoot(root),
            },
            backing,
        }
    }

    fn publish_mutation(
        mutation: ResidentPersistentTermMutation,
    ) -> ResidentPersistentTermStoreVersion {
        if let Some(area) = mutation.candidate_literal_area() {
            area.enable_admission()
                .expect("publication enables admissions on the candidate literal area");
        }
        mutation
            .into_version()
            .expect("a changing put publishes a new Store version")
    }

    #[test]
    fn canonical_empty_tuple_owned_shape_preserves_root_and_nested_tuple() {
        let vm = VmIdentityDomain::new();
        let nested = tuple_fixture_word(vm, execution_word_proof().fragment_empty_tuple());
        for (source, path) in [
            (
                OwnedTerm::portable_empty_tuple(),
                std::collections::VecDeque::new(),
            ),
            (nested.owned, std::collections::VecDeque::from([0])),
        ] {
            let mut workspace =
                crate::OwnedTermExactCompareWorkspace::for_container_shape(source, path);
            loop {
                match workspace
                    .resume_container_shape(1)
                    .unwrap_or_else(|_| panic!("valid empty tuple shape must project"))
                {
                    crate::OwnedTermContainerShapeProgress::Pending { .. } => {}
                    crate::OwnedTermContainerShapeProgress::Ready { shape, .. } => {
                        assert_eq!(shape, crate::OwnedTermContainerShape::Tuple { arity: 0 });
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn canonical_empty_tuple_info_counts_empty_keys_values_and_nested_tuples() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        for case in 0..4 {
            let nested =
                tuple_fixture_word(vm.clone(), execution_word_proof().fragment_empty_tuple());
            let (key, value, words) = match case {
                0 => (
                    OwnedTerm::portable_empty_tuple(),
                    OwnedTerm::portable_empty_tuple(),
                    5,
                ),
                1 => (
                    OwnedTerm::portable_small(7).unwrap(),
                    OwnedTerm::portable_empty_tuple(),
                    5,
                ),
                2 => (OwnedTerm::portable_empty_tuple(), nested.owned, 7),
                _ => (nested.owned, OwnedTerm::portable_empty_tuple(), 7),
            };
            let mutation =
                ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                    .put(key, value)
                    .unwrap();
            let version = publish_mutation(mutation);
            let mut info = version.begin_info();
            loop {
                match info.resume(1).unwrap() {
                    ResidentPersistentTermInfoProgress::Pending { .. } => {}
                    ResidentPersistentTermInfoProgress::NeedCapacity { required, .. } => {
                        info.reserve_work_capacity(required).unwrap()
                    }
                    ResidentPersistentTermInfoProgress::Ready {
                        count,
                        memory_bytes,
                        ..
                    } => {
                        assert_eq!(count, 1);
                        assert_eq!(memory_bytes, words * size_of::<usize>() as u64);
                        break;
                    }
                }
            }
        }
    }

    #[test]
    fn point_versions_preserve_exact_put_new_and_erase_laws() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let empty =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain());
        let inserted = empty
            .put(
                OwnedTerm::portable_small(7).unwrap(),
                OwnedTerm::portable_small(9).unwrap(),
            )
            .unwrap();
        assert_eq!(
            inserted.outcome(),
            ResidentPersistentTermPutNewOutcome::Inserted
        );
        let one = inserted.into_version().unwrap();
        assert_eq!(one.len(), 1);
        let found = one
            .lookup(OwnedTerm::portable_small(7).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(found.as_portable_atom(), None);

        let same = one
            .put_new(
                OwnedTerm::portable_small(7).unwrap(),
                OwnedTerm::portable_small(9).unwrap(),
            )
            .unwrap();
        assert_eq!(
            same.outcome(),
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame
        );
        assert!(same.into_version().is_none());
        let different = one
            .put_new(
                OwnedTerm::portable_small(7).unwrap(),
                OwnedTerm::portable_small(10).unwrap(),
            )
            .unwrap();
        assert_eq!(
            different.outcome(),
            ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent
        );
        assert!(different.into_version().is_none());

        let erased = one.erase(OwnedTerm::portable_small(7).unwrap()).unwrap();
        assert!(erased.removed());
        assert!(erased.into_version().is_empty());
    }

    #[test]
    fn put_if_changed_skips_equal_versions_and_replaces_different_values() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let inserted =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put_if_changed(
                    OwnedTerm::portable_small(7).unwrap(),
                    OwnedTerm::portable_small(9).unwrap(),
                )
                .unwrap();
        assert_eq!(
            inserted.outcome(),
            ResidentPersistentTermPutNewOutcome::Inserted
        );
        let one = inserted.into_version().unwrap();

        let same = one
            .put_if_changed(
                OwnedTerm::portable_small(7).unwrap(),
                OwnedTerm::portable_small(9).unwrap(),
            )
            .unwrap();
        assert_eq!(
            same.outcome(),
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame
        );
        assert!(same.into_version().is_none());

        let replaced = one
            .put_if_changed(
                OwnedTerm::portable_small(7).unwrap(),
                OwnedTerm::portable_small(10).unwrap(),
            )
            .unwrap();
        assert_eq!(
            replaced.outcome(),
            ResidentPersistentTermPutNewOutcome::Inserted
        );
        let two = replaced.into_version().unwrap();
        let found = two
            .lookup(OwnedTerm::portable_small(7).unwrap())
            .unwrap()
            .unwrap();
        assert_eq!(found.as_portable_small(), Some(10));
    }

    fn assert_equal_compound_put_keeps_original(cohort: bool) {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let original = tuple_fixture(vm.clone(), 19);
        let candidate = tuple_fixture(vm.clone(), 19);
        let original_probe = original.backing.clone();
        let candidate_probe = candidate.backing.clone();
        let mutation =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put(OwnedTerm::portable_small(7).unwrap(), original.owned)
                .unwrap();
        let one = publish_mutation(mutation);
        let before = one
            .lookup(OwnedTerm::portable_small(7).unwrap())
            .unwrap()
            .unwrap();
        let published_source = match &before.storage {
            OwnedTermStorage::PersistentTermValue(source) => Arc::downgrade(source),
            _ => panic!("the inserted value has one immutable Store source"),
        };
        assert!(!before.has_same_retained_root(&candidate.owned));

        let mutation = if cohort {
            one.put_cohort(
                OwnedTermCohort::new(vec![OwnedTerm::portable_small(7).unwrap(), candidate.owned])
                    .unwrap(),
            )
            .unwrap_or_else(|_| panic!("a valid same-VM pair admits semantic comparison"))
        } else {
            one.put(OwnedTerm::portable_small(7).unwrap(), candidate.owned)
                .unwrap()
        };
        let replacement = mutation.into_version();
        let after = replacement
            .as_ref()
            .unwrap_or(&one)
            .lookup(OwnedTerm::portable_small(7).unwrap())
            .unwrap()
            .unwrap();
        assert!(
            before.has_same_retained_root(&after),
            "an exactly equal put preserves the original immutable value source"
        );
        assert!(replacement.is_none());
        drop((
            candidate._manifest_owner,
            candidate._manifest_domain,
            candidate._fragment_owner,
            candidate.fragment_domain,
        ));
        assert!(candidate_probe.upgrade().is_none());
        assert!(original_probe.upgrade().is_none());
        assert!(published_source.upgrade().is_some());
        drop((before, after, one));
        drop((
            original._manifest_owner,
            original._manifest_domain,
            original._fragment_owner,
            original.fragment_domain,
        ));
        assert!(original_probe.upgrade().is_none());
        assert!(published_source.upgrade().is_none());
    }

    #[test]
    fn equal_compound_put_retains_original_source() {
        assert_equal_compound_put_keeps_original(false);
    }

    #[test]
    fn equal_compound_cohort_put_retains_original_source() {
        assert_equal_compound_put_keeps_original(true);
    }

    #[test]
    fn put_if_changed_fault_recovers_exact_candidate_owners_without_publication() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let key = tuple_fixture(vm.clone(), 17);
        let value = tuple_fixture(vm.clone(), 19);
        let key_probe = key.backing.clone();
        let value_probe = value.backing.clone();
        let empty =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain());

        arm_fault(PersistentMapFault::BeforeKernelMutation);
        let failure = match empty.put_if_changed(key.owned, value.owned) {
            Ok(_) => panic!("the armed mutation fault must reject publication"),
            Err(failure) => failure,
        };
        assert!(empty.is_empty());
        let (key_owner, value_owner, rejection) = failure.into_parts();
        assert!(matches!(
            rejection,
            ResidentPersistentTermRejection::Allocation {
                stage: "persistent-term injected fault"
            }
        ));
        assert!(key_probe.upgrade().is_some());
        assert!(value_probe.upgrade().is_some());

        assert!(matches!(
            &key_owner.storage,
            OwnedTermStorage::FragmentRoot(_)
        ));
        assert!(matches!(
            &value_owner.storage,
            OwnedTermStorage::FragmentRoot(_)
        ));
        let retried = empty.put_if_changed(key_owner, value_owner).unwrap();
        let retried = publish_mutation(retried);
        assert_eq!(retried.len(), 1);
        drop(retried);
        drop((
            key._manifest_owner,
            key._manifest_domain,
            key._fragment_owner,
            value._manifest_owner,
            value._manifest_domain,
            value._fragment_owner,
        ));
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());
    }

    #[test]
    fn literal_area_preserves_original_key_value_sharing() {
        for shared in [true, false] {
            let vm = VmIdentityDomain::new();
            let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
            let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
            let key = tuple_fixture(vm.clone(), 17);
            let value = tuple_fixture(vm.clone(), 17);
            let empty =
                ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain());
            let mutation = if shared {
                let cohort = OwnedTermCohort::new(vec![key.owned.clone(), key.owned]).unwrap();
                empty
                    .put_cohort(cohort)
                    .unwrap_or_else(|_| panic!("the original pair retains its complete cohort"))
            } else {
                empty.put(key.owned, value.owned).unwrap()
            };
            let version = mutation.into_version().unwrap();
            let lookup_key = version.snapshot().unwrap().pop().unwrap().0;
            let (_replacement, release) = version.erase(lookup_key).unwrap().into_parts();
            let release = release.unwrap();
            assert_eq!(
                release.original_area_words(),
                Ok(Some(if shared { 5 } else { 7 }))
            );
            let area = release
                .area()
                .expect("a qualified binding has one source area");
            assert_eq!(
                area.original_semantic_words(),
                u64::try_from(if shared { 5 } else { 7 }).unwrap()
            );
            assert!(area.original_physical_words() > 0);
            assert_eq!(
                area.try_admit().unwrap_err(),
                super::super::fragment_lifecycle::ResidentLiteralAreaAdmissionRejection::NotPublished
            );
            area.enable_admission().unwrap();
            let admission = area.try_admit().unwrap();
            assert_eq!(area.outstanding_admissions(), 1);
            drop(admission);
            assert_eq!(area.outstanding_admissions(), 0);
            assert!(release.is_published());
            release.retire();
            assert_eq!(
                release.original_area_words(),
                Ok(Some(if shared { 5 } else { 7 }))
            );
            assert!(matches!(
                area.try_admit(),
                Err(super::super::fragment_lifecycle::ResidentLiteralAreaAdmissionRejection::Retiring)
            ));
        }
    }

    #[test]
    fn lookup_and_snapshot_keep_value_origin_separate_from_shared_key_backing() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let fixture = tuple_fixture(vm.clone(), 17);
        let cohort = OwnedTermCohort::new(vec![fixture.owned.clone(), fixture.owned]).unwrap();
        let mutation =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put_cohort(cohort)
                .unwrap_or_else(|_| panic!("the exact original key/value cohort is admissible"));
        let version = publish_mutation(mutation);
        let mut snapshot = version.clone().begin_snapshot();
        let ResidentPersistentTermSnapshotStep::Pair {
            key,
            value,
            has_more: false,
        } = snapshot.next().unwrap()
        else {
            panic!("the one-entry snapshot must select its original pair")
        };
        assert!(matches!(&key.storage, OwnedTermStorage::FragmentRoot(_)));
        let OwnedTermStorage::PersistentTermValue(original) = &value.storage else {
            panic!("the snapshot value must retain the original table source")
        };
        let area = original
            .literal_area()
            .expect("the published value retains its complete key/value area");
        assert_eq!(area.root_count(), 2);
        assert_eq!(area.root_semantic_words(0), Some(2));
        assert_eq!(area.root_semantic_words(1), Some(2));
        let area_key = area.select_root(0).unwrap();
        let area_value = area.select_root(1).unwrap();
        assert!(area_key.shares_backing_with(&area_value));
        assert_eq!(area_key.resolve().unwrap(), area_value.resolve().unwrap());
        let first = version.lookup(key.clone()).unwrap().unwrap();
        let second = version.lookup(key.clone()).unwrap().unwrap();
        for selected in [&first, &second] {
            let OwnedTermStorage::PersistentTermValue(source) = &selected.storage else {
                panic!("point lookup must retain its actual value source")
            };
            assert!(Arc::ptr_eq(original, source));
        }
        assert!(first.has_same_retained_root(&second));
        assert_eq!(core::mem::size_of::<OwnedTerm>(), 40);
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![key, value, first, second],
            |_atom| -> Result<crate::AtomIndex, core::convert::Infallible> {
                unreachable!("this exact cohort contains only compound roots")
            },
        )
        .unwrap();
        let (roles, sources) = prepared.into_import_parts();
        assert_eq!(roles.len(), 4);
        assert_eq!(
            sources.len(),
            2,
            "physical backing cannot merge copied-key and global-value purposes"
        );
        let mut sources = sources.into_vec().into_iter();
        let copied_key = sources.next().unwrap().into_nonmoving_copy_source();
        let global_values = sources.next().unwrap().into_nonmoving_copy_source();
        assert_eq!(copied_key.root_count(), 1);
        assert_eq!(global_values.root_count(), 3);
        assert!(copied_key.immutable_literal_source_origin().is_none());
        assert!(global_values.immutable_literal_source_origin().is_some());
        drop((version, snapshot));
        assert!(fixture.backing.upgrade().is_none());
        assert!(!copied_key.retire_contained());
        assert!(fixture.backing.upgrade().is_none());
        assert!(!global_values.retire_contained());
        drop((
            fixture._manifest_owner,
            fixture._manifest_domain,
            fixture._fragment_owner,
        ));
        assert!(fixture.backing.upgrade().is_none());
        assert_eq!(fixture.fragment_domain.lifecycle_snapshot().retirements, 1);
    }

    #[test]
    fn retired_publication_identity_does_not_retain_the_original_value() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let fixture = tuple_fixture(vm.clone(), 17);
        let key = || OwnedTerm::portable_small(1).unwrap();
        let mutation =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put(key(), fixture.owned)
                .unwrap();
        let version = publish_mutation(mutation);
        let selected = version.lookup(key()).unwrap().unwrap();
        assert!(fixture.backing.upgrade().is_none());
        let prepared = OwnedTerm::prepare_same_vm_process_import_batch(
            vec![selected],
            |_| -> Result<crate::AtomIndex, core::convert::Infallible> { unreachable!() },
        )
        .unwrap();
        let (_, sources) = prepared.into_import_parts();
        let source = sources
            .into_vec()
            .pop()
            .unwrap()
            .into_nonmoving_copy_source();
        let origin = source.immutable_literal_source_origin().unwrap().clone();
        let publication = origin.persistent_publication().unwrap();
        assert!(publication.is_published());
        let (empty, release) = version.erase(key()).unwrap().into_parts();
        let release = release.unwrap();
        assert!(origin.matches_persistent_source(release.source()));
        release.retire();
        assert!(!publication.is_published());
        drop((version, empty, release));
        assert!(fixture.backing.upgrade().is_none());
        assert!(!source.retire_contained());
        assert!(fixture.backing.upgrade().is_none());
        assert!(
            !publication.is_published(),
            "the same cell survives without user roots"
        );
    }

    #[test]
    fn closed_destination_refusal_keeps_original_source_roles_after_table_retirement() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let fixture = tuple_fixture(vm.clone(), 19);
        let mutation =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put(OwnedTerm::portable_small(1).unwrap(), fixture.owned)
                .unwrap();
        let original = publish_mutation(mutation);
        let borrowed = original
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let OwnedTermStorage::PersistentTermValue(source) = &borrowed.storage else {
            panic!("lookup must keep the original value source")
        };
        let binding = Arc::downgrade(source);
        let unchanged = original
            .put(OwnedTerm::portable_small(1).unwrap(), borrowed)
            .unwrap();
        assert!(
            unchanged.into_version().is_none(),
            "an equal put remains a no-op"
        );
        let borrowed = original
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        drop(original);
        let OwnedTermStorage::PersistentTermValue(source) = &borrowed.storage else {
            panic!("the retained result keeps its source after table retirement")
        };
        assert_eq!(Arc::strong_count(source), 1);
        assert_eq!(binding.as_ptr(), Arc::as_ptr(source));
        _publication_owner.begin_close();
        let empty =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain());
        let failure = match empty.put(OwnedTerm::portable_small(2).unwrap(), borrowed) {
            Ok(_) => panic!("a closed destination cannot publish a copied value"),
            Err(failure) => failure,
        };
        let (_, borrowed, rejection) = failure.into_parts();
        assert_eq!(
            rejection,
            ResidentPersistentTermRejection::PublicationClosed
        );
        assert!(empty.is_empty());
        let OwnedTermStorage::PersistentTermValue(source) = &borrowed.storage else {
            panic!("refusal must retain the exact original source role")
        };
        assert_eq!(binding.as_ptr(), Arc::as_ptr(source));
        let failure = match empty.put(borrowed, OwnedTerm::portable_small(3).unwrap()) {
            Ok(_) => panic!("a closed destination cannot publish a copied key"),
            Err(failure) => failure,
        };
        let (borrowed, _, rejection) = failure.into_parts();
        assert_eq!(
            rejection,
            ResidentPersistentTermRejection::PublicationClosed
        );
        assert!(empty.is_empty());
        let storage = vec![OwnedTerm::portable_small(4).unwrap(), borrowed];
        let original_pointer = storage.as_ptr();
        let original_capacity = storage.capacity();
        let cohort = OwnedTermCohort::from_preallocated(storage).unwrap();
        let failure = match empty.put_cohort(cohort) {
            Ok(_) => panic!("a closed destination cannot publish a copied cohort"),
            Err(failure) => failure,
        };
        let (cohort, rejection) = failure.into_parts();
        assert_eq!(
            rejection,
            ResidentPersistentTermRejection::PublicationClosed
        );
        let storage = cohort.into_exact_terms();
        assert_eq!(storage.as_ptr(), original_pointer);
        assert_eq!(storage.capacity(), original_capacity);
        let borrowed = storage.into_iter().nth(1).unwrap();
        let OwnedTermStorage::PersistentTermValue(source) = &borrowed.storage else {
            panic!("cohort refusal must preserve its original value source")
        };
        assert_eq!(binding.as_ptr(), Arc::as_ptr(source));
        assert!(empty.is_empty());
        drop(borrowed);
        assert!(fixture.backing.upgrade().is_none());
    }

    #[test]
    fn ordinary_raw_same_backing_inputs_still_refuse_before_normalization() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (owner, _lease) = runtime.claim_term_domain_owner().unwrap();
        let fixture = tuple_fixture(vm, 17);
        let peer = fixture.owned.clone();
        let empty = ResidentPersistentTermStoreVersion::new(owner.fragment_publication_domain());
        let failure = empty
            .put(fixture.owned, peer)
            .err()
            .expect("raw independent roles share a backing");
        let (key, value, rejection) = failure.into_parts();
        assert_eq!(rejection, ResidentPersistentTermRejection::Invariant);
        assert!(key.has_same_retained_root(&value));
        assert!(matches!(&key.storage, OwnedTermStorage::FragmentRoot(_)));
        assert!(matches!(&value.storage, OwnedTermStorage::FragmentRoot(_)));
        assert!(empty.is_empty());
        assert!(fixture.backing.upgrade().is_some());
        drop((key, value));
        assert!(fixture.backing.upgrade().is_none());
    }

    #[test]
    fn shared_source_inputs_copy_into_an_open_destination_after_source_close() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (destination_owner, _lease) = runtime.claim_term_domain_owner().unwrap();
        let fixture = tuple_fixture(vm, 19);
        let original = ResidentPersistentTermStoreVersion::new(fixture.fragment_domain.clone())
            .put(OwnedTerm::portable_small(1).unwrap(), fixture.owned)
            .unwrap();
        let original = publish_mutation(original);
        let borrowed = original
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let peer = original
            .lookup(OwnedTerm::portable_small(1).unwrap())
            .unwrap()
            .unwrap();
        let OwnedTermStorage::PersistentTermValue(source) = &borrowed.storage else {
            panic!("actual lookup source");
        };
        let binding = Arc::downgrade(source);
        assert!(Arc::strong_count(source) > 1);
        let mut same = original
            .put(OwnedTerm::portable_small(1).unwrap(), peer)
            .unwrap();
        let unused = same.take_unused_inputs().collect::<Vec<_>>();
        assert_eq!(unused.len(), 2);
        let OwnedTermStorage::PersistentTermValue(source) = &unused[1].storage else {
            panic!("no-op returns its source role");
        };
        assert_eq!(binding.as_ptr(), Arc::as_ptr(source));
        assert!(same.into_version().is_none());
        drop(unused);
        fixture._fragment_owner.close();
        let empty = ResidentPersistentTermStoreVersion::new(
            destination_owner.fragment_publication_domain(),
        );
        let copied = empty
            .put(OwnedTerm::portable_small(2).unwrap(), borrowed.clone())
            .unwrap();
        let copied = publish_mutation(copied);
        let selected = copied
            .lookup(OwnedTerm::portable_small(2).unwrap())
            .unwrap()
            .unwrap();
        assert!(!borrowed.has_same_retained_root(&selected));
        assert_eq!(
            copied
                .store
                .persistent_term_value_equals(
                    &PersistentRoot::inline(
                        super::super::persistent_map::PortableImmediate::small(2).unwrap()
                    ),
                    &borrowed.clone_persistent_root_for_semantics(),
                )
                .unwrap(),
            Some(true)
        );
        // The key must copy even though its value bypasses value-source creation.
        let keyed = empty
            .put(borrowed.clone(), OwnedTerm::portable_small(3).unwrap())
            .unwrap();
        let keyed = publish_mutation(keyed);
        assert_eq!(
            keyed
                .lookup(borrowed.clone())
                .unwrap()
                .unwrap()
                .as_portable_small(),
            Some(3)
        );
        let keys = keyed.snapshot().unwrap();
        assert!(!keys[0].0.has_same_retained_root(&borrowed));
        let (_, release) = keyed.erase(borrowed.clone()).unwrap().into_parts();
        assert!(release.is_none());
        let cohort = OwnedTermCohort::new(vec![
            OwnedTerm::portable_small(4).unwrap(),
            borrowed.clone(),
        ])
        .unwrap();
        let copied_cohort = empty
            .put_cohort(cohort)
            .unwrap_or_else(|_| panic!("qualified source cohort copies"));
        let copied_cohort = publish_mutation(copied_cohort);
        let cohort_value = copied_cohort
            .lookup(OwnedTerm::portable_small(4).unwrap())
            .unwrap()
            .unwrap();
        assert!(!cohort_value.has_same_retained_root(&borrowed));
        drop((original, borrowed));
        assert!(binding.upgrade().is_none());
        assert!(
            fixture.backing.upgrade().is_none(),
            "copied bindings retain no previous source forest"
        );
        assert!(
            selected
                .clone_persistent_root_for_semantics()
                .fragment_root()
                .unwrap()
                .resolve()
                .is_ok()
        );
    }

    #[test]
    fn compound_owners_retire_only_after_every_store_version_retires() {
        let vm = VmIdentityDomain::new();
        let runtime = crate::VmIdentityRuntimeOwner::new(vm.clone());
        let (_publication_owner, publication) = runtime.claim_term_domain_owner().unwrap();
        let key = tuple_fixture(vm.clone(), 17);
        let value = tuple_fixture(vm.clone(), 19);
        let key_probe = key.backing.clone();
        let value_probe = value.backing.clone();
        let key_domain = key.fragment_domain.clone();
        let value_domain = value.fragment_domain.clone();
        let key_query = tuple_fixture(vm.clone(), 17).owned;
        let mutation =
            ResidentPersistentTermStoreVersion::new(publication.fragment_publication_domain())
                .put(key.owned, value.owned)
                .unwrap();
        let inserted = publish_mutation(mutation);
        let selected = inserted.lookup(key_query).unwrap().unwrap();
        let OwnedTermStorage::PersistentTermValue(source) = &selected.storage else {
            panic!("a compound value has one published Store source")
        };
        let published_source = Arc::downgrade(source);
        let area = source
            .literal_area()
            .expect("the inserted pair owns one published literal area");
        assert_eq!(area.root_count(), 2);
        assert_eq!(area.original_semantic_words(), 7);
        assert_eq!(area.root_semantic_words(0), Some(2));
        assert_eq!(area.root_semantic_words(1), Some(2));
        assert!(area.is_live());
        drop(selected);
        drop((
            key._manifest_owner,
            key._manifest_domain,
            key._fragment_owner,
        ));
        drop((
            value._manifest_owner,
            value._manifest_domain,
            value._fragment_owner,
        ));
        assert!(key_probe.upgrade().is_none());
        assert!(value_probe.upgrade().is_none());

        let snapshot = inserted.snapshot().unwrap();
        drop(inserted);
        assert!(published_source.upgrade().is_some());
        drop(snapshot);
        assert!(published_source.upgrade().is_none());
        assert_eq!(key_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(value_domain.lifecycle_snapshot().retirements, 1);
    }
}
