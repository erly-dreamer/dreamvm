//! Private term-only RegionSet core.
//!
//! The selected [`RegionSetOwner`] owns a stable safe core with independent
//! initialized direct buffers and typed cold records. `dreamvm-gc::ProcessHeap`
//! embeds exactly one. Its exact publication marker drives shallow root admission and
//! its consuming stopped kernel performs growth, relocation, collection,
//! rollback, and terminal retirement.
//!
//! No attachment carrier, occupancy clock, publication guard, or attached
//! receipt exists here.

use super::term_domain::{PublicationTargetReceipt, SchedulerTermLease, TermDomainClockRejection};
use super::{ExecutionWordError, ExecutionWordProof, RegionOwnerGeneration, TermScopeEpoch};

mod storage;

pub(in crate::execution_word) use storage::prepare_activated_module_literal_hamt_cohort;
pub(in crate::execution_word) use storage::{
    copy_persistent_binding_original_roots, seal_nested_store_owned_fragment,
};

#[cfg(feature = "map-census-consumer")]
#[doc(hidden)]
pub use storage::run_map_census_consumer;
pub use storage::{
    ActivatedInlineMapQuery, ActivatedInlineMapValue, BuiltTerm, CanonicalMapBuildBudget,
    DirectBinaryArithOp, DirectMapLookupOutcome, DirectMapProbeKey, FastBinaryArithResult,
    FlatMapImmediateLookup, LocalFunAllocationInput, ModuleLiteralTermBuildPreparationRejection,
    NonemptyListFastPath, OwnedBinaryBytes, OwnedBitstringBytes,
    OwnedTermTermBuildPreparationRejection, PortableSmallMessage, PreparedDirectHamtInsertRoute,
    PreparedDirectHamtPointCandidates, PreparedDirectHamtPointTerminal,
    PreparedGetMapElementsSelectionBatch, PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
    PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
    PreparedGetMapElementsSelectionBatchTransfer, PreparedLexicalSemanticOperandRef,
    PreparedLexicalSemanticPurpose, PreparedLexicalSemanticResult,
    PreparedLexicalSemanticWorkspace, PreparedLexicalSemanticWorkspaceFailure,
    PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
    PreparedLexicalSemanticWorkspaceOwnerTransferStorage, PreparedLexicalSemanticWorkspaceProgress,
    PreparedLexicalSemanticWorkspaceRejection, PreparedLexicalSemanticWorkspaceTransfer,
    PreparedMapUpdateCandidateSemanticFailure, PreparedMapUpdateCandidateSemanticProgress,
    PreparedMapUpdateCandidateSemanticRejection, PreparedMapUpdateCandidateSemanticRootBankFailure,
    PreparedMapUpdateCandidateSemanticRootBankStep, PreparedMapUpdateCandidateSemanticWorkspace,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    PreparedMapUpdateCandidateSemanticWorkspaceTransfer, PreparedMapUpdateFlatPromotion,
    PreparedMapUpdatePointReceipt, PreparedMapUpdatePointRoute, PreparedMapUpdateResidentRootSet,
    PreparedMapUpdateResidentSemanticRootNeed, PreparedMapUpdateSemanticPlanRejection,
    PreparedMapUpdateSourceKind, PreparedModuleLiteralTermBuild, PreparedOwnedTermTermBuild,
    PreparedRegionSetSameOwnerMessageConversion, PreparedResidentBinaryMatchCompletion,
    PreparedResidentBinaryMatchSource, PreparedResidentBinaryMatchValue,
    PreparedResidentMapIterationRun, PreparedResidentMapIterationSelection,
    PreparedResidentMapSnapshotEntry, PreparedResidentMapSnapshotOrder,
    PreparedResidentMapSnapshotProgress, PreparedResidentScalarSnapshotBatch, PreparedTermBuild,
    PreparedTermBuildCohortPlan, PreparedTermBuildPlan, PreparedTermBuildPlanTransfer,
    PreparedTermBuildTransfer, RegionSetBinaryInput, RegionSetBinarySizeInteger,
    RegionSetBoundRootAdmissionView, RegionSetBoundedMapProjection, RegionSetCollectionCommit,
    RegionSetCollectionExcludedReachability, RegionSetCollectionKind,
    RegionSetCollectionMarkedFacts, RegionSetCollectionRejection, RegionSetCollectionRootRange,
    RegionSetCollectionRootSelection, RegionSetDeferredCollection, RegionSetDetachedMailboxCohort,
    RegionSetDetachedMessageCommit, RegionSetDetachedTermDetachRejection,
    RegionSetEtfEncodeIdentity, RegionSetEtfEncodeMapCursor, RegionSetEtfEncodeStep,
    RegionSetEtfEncodeValue, RegionSetFlatMapMergeReuseStep, RegionSetFlatMergeCollectionRefresh,
    RegionSetFragmentDetachCancellation, RegionSetFragmentDetachPreparationFailure,
    RegionSetFragmentDetachProgress, RegionSetFragmentDetachPublication,
    RegionSetFragmentDetachRejection, RegionSetFragmentDetachReport,
    RegionSetFragmentDetachSession, RegionSetFragmentDetachSessionOwnerRestoreStorage,
    RegionSetFragmentDetachSessionOwnerTransferStorage, RegionSetFragmentDetachSessionTransfer,
    RegionSetFragmentDetachStep, RegionSetFragmentInstallFailure,
    RegionSetFragmentInstallRejection, RegionSetFragmentInstallReport,
    RegionSetFragmentInstallVHeapBase, RegionSetFunEnvironmentProjectionRejection,
    RegionSetFunMetadata, RegionSetGcScratch, RegionSetGraphCopyCommitLoan,
    RegionSetHeapRootPlacement, RegionSetHeapWordObservation, RegionSetImportedTermBuildCommit,
    RegionSetIncomingMessageAllocation, RegionSetInlineMapKey, RegionSetInlineMapQuery,
    RegionSetInlineMapUpdate, RegionSetIntegerSignMagnitude, RegionSetListItem, RegionSetListVisit,
    RegionSetLiteralAreaFragmentScan, RegionSetLiteralAreaFragmentSpan, RegionSetLiteralAreaGcNeed,
    RegionSetLiteralAreaGcNeedRootSource, RegionSetLiteralAreaGcNeedRootSpan,
    RegionSetLiteralMessageBudget, RegionSetLiteralMessageCarrierSource,
    RegionSetLiteralMessageCopyFailure, RegionSetLiteralMessageLane,
    RegionSetLiteralMessageOrdinal, RegionSetLiteralMessageProgress, RegionSetLiteralMessageRoots,
    RegionSetLiteralReleaseCommit, RegionSetMapLookupRejection, RegionSetMapUpdatePointCommit,
    RegionSetMapUpdatePointFailure, RegionSetMapUpdatePointRejection, RegionSetMapValueRef,
    RegionSetNativeRecordFieldIdentity, RegionSetNativeRecordFieldProjection,
    RegionSetNativeRecordRef, RegionSetNumber, RegionSetOwner, RegionSetPersistentMapPairFailure,
    RegionSetPersistentMapPairRejection, RegionSetPersistentMapSnapshotDirection,
    RegionSetPersistentMapSnapshotRole, RegionSetPinnedRootScratch, RegionSetPinnedTerm,
    RegionSetPinnedTermBatchRejection, RegionSetPinnedTermOwnerRestoreStorage,
    RegionSetPinnedTermOwnerTransferStorage, RegionSetPinnedTermRejection,
    RegionSetPinnedTermTransfer, RegionSetPinnedTermTransferRejection,
    RegionSetPortableHashAlgorithm, RegionSetPortableHashCapacityNeed,
    RegionSetPortableHashProgress, RegionSetPortableHashRejection, RegionSetPortableHashSession,
    RegionSetPortableHashSessionOwnerRestoreStorage,
    RegionSetPortableHashSessionOwnerTransferStorage, RegionSetPortableHashSessionTransfer,
    RegionSetResidentListCell, RegionSetRetainedFragmentSource, RegionSetRootAdmissionView,
    RegionSetSameOwnerMessageConversionAttempt, RegionSetScalarBinaryMatch, RegionSetSegment,
    RegionSetSegmentMut, RegionSetSegmentState, RegionSetSemanticPairLoan,
    RegionSetSemanticWorkspaceTransferRejection, RegionSetTermBuildOutputs,
    RegionSetTermBuildRejection, RegionSetTermProjectionRejection, RegionSetTermReadLoan,
    RegionSetTermReadStep, RegionSetTermRef, RegionSetTermRefRejection, RegionSetTermWalkControl,
    RegionSetTermWalkEdge, RegionSetTermWalkEvent, RegionSetTermWalkVisit, RegionSetTupleRef,
    ResidentBinaryMatchFlags, ResidentBinaryMatchSource, ResidentBinaryMatchTailBuild,
    ResidentBinaryMatchWords, ResidentProcessDictionary, ResidentProcessDictionaryCandidate,
    ResidentProcessDictionaryCandidateRejection, ResidentProcessDictionaryEntry,
    ResidentProcessDictionaryReadError, RetainedBinaryRange, SelectedSendCopyObservation,
    SelectedSendCopyRole, SelectedSendLiteralAdmissionFailure, SelectedSendLiteralClaims,
    SelectedTermBuildProgress, SelectedTermBuildSession, SelectedTermBuildSessionTransfer,
    SelectedTermBuildStep, TermBuildPlanPreparationRejection, TermBuildRootCohort,
    TermBuildRootMap, TermBuildRootMapRejection, TermBuilder, YoungAllocError, YoungBuildEvent,
    YoungBuildIdentity, YoungBuildLayout, YoungBuildSource, YoungCursor, YoungCursorCommit,
};
pub use storage::{
    RegionSetWritableAppendMode, RegionSetWritableAppendRejection,
    RegionSetWritableTailFinishRejection,
};

#[cfg(test)]
#[allow(
    dead_code,
    reason = "type-checked only: the ambiguous-trait calls prove the carriers are not Clone or Send"
)]
fn assert_region_set_term_ref_is_move_only_and_thread_bound() {
    struct InvalidClone;
    trait AmbiguousIfClone<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfClone<()> for T {}
    impl<T: Clone> AmbiguousIfClone<InvalidClone> for T {}
    let _ = <RegionSetTermRef<'static> as AmbiguousIfClone<_>>::check;
    let _ = <RegionSetPinnedTerm as AmbiguousIfClone<_>>::check;
    let _ = <TermBuilder<'static> as AmbiguousIfClone<_>>::check;
    let _ = <OwnedBinaryBytes as AmbiguousIfClone<_>>::check;
    let _ = <OwnedBitstringBytes as AmbiguousIfClone<_>>::check;
    let _ = <PreparedTermBuildPlan as AmbiguousIfClone<_>>::check;
    let _ = <TermBuildRootMap as AmbiguousIfClone<_>>::check;

    struct InvalidSend;
    trait AmbiguousIfSend<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSend<()> for T {}
    impl<T: ?Sized + Send> AmbiguousIfSend<InvalidSend> for T {}
    let _ = <RegionSetTermRef<'static> as AmbiguousIfSend<_>>::check;
    let _ = <RegionSetPinnedTerm as AmbiguousIfSend<_>>::check;
    let _ = <TermBuilder<'static> as AmbiguousIfSend<_>>::check;
    let _ = <PreparedTermBuildPlan as AmbiguousIfSend<_>>::check;
    let _ = <TermBuildRootMap as AmbiguousIfSend<_>>::check;

    struct InvalidSync;
    trait AmbiguousIfSync<Marker> {
        fn check() {}
    }
    impl<T: ?Sized> AmbiguousIfSync<()> for T {}
    impl<T: ?Sized + Sync> AmbiguousIfSync<InvalidSync> for T {}
    let _ = <RegionSetTermRef<'static> as AmbiguousIfSync<_>>::check;
    let _ = <RegionSetPinnedTerm as AmbiguousIfSync<_>>::check;
    let _ = <TermBuilder<'static> as AmbiguousIfSync<_>>::check;
    let _ = <PreparedTermBuildPlan as AmbiguousIfSync<_>>::check;
    let _ = <TermBuildRootMap as AmbiguousIfSync<_>>::check;
}

/// Why the canonical RegionSet owner could not be built.
///
/// This error keeps term-domain refusal distinct from a real
/// allocation failure. The internal-layout arm is an implementation-invariant
/// rejection and never relabels allocator exhaustion.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetOwnerBuildRejection {
    /// The scheduler lease and requested VM identity are from different VMs.
    VmDomainMismatch,
    /// The exact scheduler lease cannot mint another owner in its term domain.
    TermDomain(TermDomainClockRejection),
    /// The selected B5 allocation could not be obtained.
    AllocationFailure,
    /// The fixed empty B5 layout failed its internal consistency checks.
    EmptyLayoutInvariant,
}

impl core::fmt::Display for RegionSetOwnerBuildRejection {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::VmDomainMismatch => {
                formatter.write_str("RegionSet scheduler lease belongs to a different VM")
            }
            Self::TermDomain(rejection) => rejection.fmt(formatter),
            Self::AllocationFailure => formatter.write_str("RegionSet allocation failed"),
            Self::EmptyLayoutInvariant => {
                formatter.write_str("RegionSet empty-layout invariant failed")
            }
        }
    }
}

impl std::error::Error for RegionSetOwnerBuildRejection {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::TermDomain(rejection) => Some(rejection),
            Self::VmDomainMismatch | Self::AllocationFailure | Self::EmptyLayoutInvariant => None,
        }
    }
}

/// Non-authoritative identity of one RegionSet root-scan admission.
///
/// The value carries only a weak term-domain stamp plus the exact owner
/// generation and lexical scope epoch. It retains no VM identity, term domain,
/// RegionSet owner, or backing. It grants neither projection nor mutation. The
/// scheduler retains it inside its non-escaping compatibility scan grant.
#[doc(hidden)]
#[derive(Clone)]
pub struct RegionRootScanIdentity {
    stamp: PublicationTargetReceipt,
}

impl RegionRootScanIdentity {
    /// Exact owner generation named by this identity.
    #[must_use]
    pub const fn owner_generation(&self) -> RegionOwnerGeneration {
        self.stamp.generation()
    }

    /// Exact lexical scope epoch named by this identity.
    #[must_use]
    pub const fn scope_epoch(&self) -> TermScopeEpoch {
        self.stamp.epoch()
    }

    /// Whether both weak stamps name the same live-domain publication.
    ///
    /// This comparison retains neither domain and grants no owner access. It
    /// exists so process-owned, host-only semantic indexes can reject a stale
    /// cache after any RegionSet replacement or lexical scope transition.
    #[must_use]
    pub fn same_publication(&self, other: &Self) -> bool {
        self.stamp.same_publication(&other.stamp)
    }

    /// Compare the exact original owner across lexical scope changes.
    ///
    /// This grants no access or mutation. Deferred collection additionally
    /// validates its original descriptor and complete root coordinates.
    #[doc(hidden)]
    #[must_use]
    pub fn same_owner_generation(&self, other: &Self) -> bool {
        self.stamp.same_owner_generation(&other.stamp)
    }

    #[cfg(test)]
    fn domain_strong_count_for_test(&self) -> usize {
        self.stamp.domain_strong_count()
    }

    #[cfg(test)]
    fn domain_is_live_for_test(&self) -> bool {
        self.stamp.domain_is_live()
    }
}

impl core::fmt::Debug for RegionRootScanIdentity {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("RegionRootScanIdentity")
            .field("owner_generation", &self.owner_generation())
            .field("scope_epoch", &self.scope_epoch())
            .finish_non_exhaustive()
    }
}

/// Shallow owner-qualified class of one admitted execution root.
///
/// This is starting-locus evidence only. It does not trace an object, prove a
/// complete graph walk, or authorize collection completion or quiescence.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionRootLocus {
    /// An immediate execution value with no owner-relative locus.
    Immediate,
    /// An exact object start in one of the owner's direct spaces.
    Direct,
    /// An exact object start in one currently occupied external owner slot.
    External,
}

/// Why an execution root was not admitted by its exact RegionSet owner.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionRootValidationRejection {
    /// The private owner allocation or its trusted control data is malformed.
    OwnerStorageMalformed,
    /// The scan identity names another VM term domain.
    DomainMismatch,
    /// The scan identity names another RegionSet-owner generation.
    OwnerGenerationMismatch {
        /// Live owner generation.
        owner: RegionOwnerGeneration,
        /// Generation carried by the scan identity.
        admitted: RegionOwnerGeneration,
    },
    /// The scan identity names another lexical term-scope epoch.
    ScopeEpochMismatch {
        /// Live owner scope epoch.
        owner: TermScopeEpoch,
        /// Epoch carried by the scan identity.
        admitted: TermScopeEpoch,
    },
    /// The execution word is structurally malformed or heap-private.
    Word(ExecutionWordError),
    /// A direct address lies outside both direct spaces.
    DirectOutsideOwner,
    /// A direct address is inside an owner space but not at an object start.
    DirectNotObjectStart,
    /// A direct word's encoded kind disagrees with the indexed object start.
    DirectShapeMismatch,
    /// An external word names no allocated owner slot.
    ExternalSlotMissing,
    /// An external coordinate is not the exact qualified B5 descriptor root.
    ExternalCoordinateOutsideBacking,
    /// An external word's encoded kind disagrees with its exact object start.
    ExternalShapeMismatch,
    /// The external backing's retained start metadata is internally malformed.
    ExternalMalformedObject,
}

impl ExecutionWordProof {
    /// Run a migration proof with one empty canonical RegionSet owner.
    ///
    /// The owner exists only inside the higher-ranked callback, cannot escape,
    /// and is never installed in `dreamvm_gc::ProcessHeap`.
    /// Its marker issues one initial lexical scope epoch. Root-scan identity
    /// capture does not advance that epoch.
    ///
    /// # Errors
    ///
    /// Returns a typed term-domain, allocation, or internal-layout rejection.
    /// The callback is not entered on any failure.
    #[doc(hidden)]
    pub fn with_empty_region_set_owner<R>(
        &self,
        lease: &SchedulerTermLease,
        run: impl for<'owner> FnOnce(&'owner mut RegionSetOwner) -> R,
    ) -> Result<R, RegionSetOwnerBuildRejection> {
        let mut owner = RegionSetOwner::build_empty(lease)?;
        Ok(run(&mut owner))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::{
        RegionRootLocus, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner,
        execution_word_proof,
    };

    fn domain() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        (runtime_owner, owner, lease)
    }

    #[test]
    fn escaped_root_scan_identity_retains_no_domain_owner_or_b5_allocation() {
        let (identity, vm_probe) = {
            let (runtime_owner, _domain_owner, lease) = domain();
            let vm_probe = runtime_owner.weak_identity_liveness_probe();
            let identity = execution_word_proof()
                .with_empty_region_set_owner(&lease, |owner| {
                    owner
                        .root_scan_identity(&lease)
                        .expect("the owner and lease share one term domain")
                })
                .expect("the proof callback mints one exact owner");

            assert!(identity.domain_is_live_for_test());
            assert!(identity.domain_strong_count_for_test() > 0);
            assert!(vm_probe.is_live());
            assert!(vm_probe.strong_count() > 0);
            (identity, vm_probe)
        };

        assert!(!identity.domain_is_live_for_test());
        assert_eq!(identity.domain_strong_count_for_test(), 0);
        assert!(!vm_probe.is_live());
        assert_eq!(vm_probe.strong_count(), 0);

        let (_fresh_runtime, _fresh_domain_owner, fresh_lease) = domain();
        let rejection = execution_word_proof()
            .with_empty_region_set_owner(&fresh_lease, |fresh_owner| {
                fresh_owner.shallow_validate_root_word(&identity, execution_word_proof().nil())
            })
            .expect("the fresh domain mints its own exact owner");
        assert_eq!(
            rejection,
            Err(RegionRootValidationRejection::DomainMismatch)
        );
    }

    proptest! {
        #[test]
        fn every_b5_immediate_is_owner_neutral_and_epoch_stable(
            values in proptest::collection::vec(any::<i32>(), 0..128),
        ) {
            let proof = execution_word_proof();
            let (_runtime_owner, _domain_owner, lease) = domain();
            proof
                .with_empty_region_set_owner(&lease, |owner| {
                    let before = lease.lifecycle_snapshot();
                    let identity = owner.root_scan_identity(&lease).unwrap();
                    for value in values {
                        let word = proof.small(i64::from(value)).unwrap();
                        prop_assert_eq!(
                            owner.shallow_validate_root_word(&identity, word),
                            Ok(RegionRootLocus::Immediate)
                        );
                    }
                    prop_assert_eq!(
                        owner.shallow_validate_root_word(&identity, proof.nil()),
                        Ok(RegionRootLocus::Immediate)
                    );
                    prop_assert_eq!(
                        owner.shallow_validate_root_word(&identity, proof.non_value()),
                        Ok(RegionRootLocus::Immediate)
                    );
                    let after = lease.lifecycle_snapshot();
                    prop_assert_eq!(
                        after.term_scope_epochs_issued,
                        before.term_scope_epochs_issued,
                    );
                    Ok(())
                })
                .unwrap()?;
        }
    }
}
