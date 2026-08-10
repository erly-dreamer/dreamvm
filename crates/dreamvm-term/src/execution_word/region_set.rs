//! Private term-only owner core for the selected RegionSet contract.
//!
//! This module is deliberately narrower than a usable heap backend. It owns
//! two stable direct-address spaces, a publication-target marker, and a lazy
//! cold attachment directory as one move-only value. Its only inhabited cold
//! payload is the guarded append-only unique Fragment proof. The only
//! cross-crate operations expose a non-authoritative scan identity and shallow
//! root-locus validation to the scheduler's migration adapter. The owner does
//! not participate in production process storage, collection, retirement, or
//! slot reuse.
//!
//! The direct-start index and cold page geometry are prototype inputs rather
//! than selected policy. In particular, the implementation does not choose a
//! production block-growth rule or a fixed attachment-page size.

#![allow(
    dead_code,
    reason = "the owner remains migration-only until the atomic production embedding"
)]

use core::marker::PhantomData;
use core::mem::size_of;
use std::num::{NonZeroU32, NonZeroU64, NonZeroUsize};
use std::rc::Rc;

use crate::external_manifest::ManifestAttachmentTransitionRejection;

use super::fragment_lifecycle::{
    RootId, RootResolutionRejection, SealedFragmentBacking, UniqueAttachmentCandidate,
    UniqueFragmentIdentity,
};
use super::structural_fragment::{
    CompactTupleConsBackingV1, CompactTupleConsProjectionRejection, FragmentObjectShape,
    ResolvedCompactTupleConsRoot,
};
use super::term_domain::{
    PublicationTargetClaim, PublicationTargetMarker, PublicationTargetReceipt, SchedulerTermLease,
    TermDomainClockRejection, TermPublicationGuard, TermPublicationGuardRejection,
};
use super::{
    DecodedExecutionWord, DecodedFragmentStorageWord, DirectKind, DirectReference, ExecutionWord,
    ExecutionWordError, ExecutionWordProof, ExternalKind, ExternalReference, FragmentStorageWord,
    FragmentStorageWordError, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, ObjectStorageControl,
    ObjectStorageWord, RegionOwnerGeneration, TermScopeEpoch,
};

#[allow(
    unsafe_code,
    reason = "ADR 0049 confines the canonical B5 storage kernel to this private module"
)]
mod storage;
mod storage_kernel;

pub use storage_kernel::{
    RegionSetAllocationLayout, RegionSetAuthorityCandidate, RegionSetAuthorityCandidateReport,
    RegionSetKernelDisposition, RegionSetKernelEvidence, RegionSetLayoutSection,
    RegionSetObservedStartShape, RegionSetStartIndexObservation, RegionSetStorageCandidate,
    RegionSetStorageCandidateReport, RegionSetStorageExtent, RegionSetStorageGeometry,
    RegionSetStorageKernelRejection, RegionSetStorageLayoutPlan, RegionSetStorageSection,
};
#[cfg(feature = "unsafe-region-set-storage-tournament")]
pub use storage_kernel::{
    RegionSetB4EvidenceInput, RegionSetB4EvidenceRun, RegionSetB4ObservationScope,
    RegionSetStorageEvidenceAllocation, RegionSetStorageEvidenceAllocationFailure,
    RegionSetStorageEvidenceAllocatorSnapshot, RegionSetStorageEvidenceAuthority,
    RegionSetStorageEvidenceFailure, RegionSetStorageEvidenceFaultPoint,
    RegionSetStorageEvidenceInputKind, RegionSetStorageEvidenceRejection,
    RegionSetStorageGrowthReport,
};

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
    /// An external word names an allocated but unpublished owner slot.
    ExternalSlotVacant,
    /// An external coordinate lies outside the retained Fragment backing.
    ExternalCoordinateOutsideBacking,
    /// An external coordinate is not an exact object start.
    ExternalNotObjectStart,
    /// An external word's encoded kind disagrees with its exact object start.
    ExternalShapeMismatch,
    /// The external backing's retained start metadata is internally malformed.
    ExternalMalformedObject,
}

/// Move-only term-only owner core for the selected RegionSet contract.
///
/// This proof type has no independently callable constructor or field
/// projection surface. [`ExecutionWordProof::with_empty_region_set_owner`]
/// lends one empty owner only inside a higher-ranked proof callback. Its public
/// cross-crate scan operations grant only non-authoritative shallow root
/// validation. The owner is not embedded in `ProcessHeap`, and its private
/// layout is not a stable contract.
#[doc(hidden)]
pub struct RegionSetOwner {
    marker: PublicationTargetMarker,
    young: DirectProcessSpace,
    old: DirectProcessSpace,
    cold: ColdAttachmentDirectory,
}

/// Identity of one inactive safe owner-placement candidate.
///
/// These candidates exist only to make the Slice 5b placement decision
/// reproducible. No candidate is a production `ProcessHeap` authority.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetPlacementCandidate {
    /// Box the current semantic prototype without changing its internals.
    BoxedSemanticPrototype,
    /// Box a marker plus a lazy box containing the current direct and cold
    /// semantic components.
    LazySplitSemanticPrototype,
    /// Box a 40-byte compact-marker core whose three optional boxes retain
    /// the current direct and cold semantic components.
    CompactBoxedComponents,
    /// Box a 40-byte compact-marker core whose three optional boxes directly
    /// contain one fixed direct backing or cold page.
    CompactFixedBacking,
}

/// Semantic status of one inactive owner-placement composition.
///
/// A composition can satisfy every numeric placement bound while remaining
/// unselectable because it cannot preserve the complete RegionSet contract.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetPlacementSemanticStatus {
    /// The composition proves every semantic law required for selection.
    CompleteSelectionContract,
    /// The composition retains the current semantic prototype, which has no
    /// selected production growth or relocation policy.
    RetainsSemanticPrototypeOnly,
    /// The compact marker has no owner-bound proof joining it to the exact
    /// scheduler term domain.
    CompactDomainScopeUnproven,
    /// The backing is bounded by one compile-time capacity and cannot grow
    /// without adding an unbounded chain or another owner descriptor.
    CompactDomainScopeAndScalableGrowthUnproven,
}

/// Exact requested-layout evidence for one inactive placement candidate.
///
/// Indirection depths count pointer dereferences from the thin owner handle in
/// `ProcessHeap` through the final direct word backing or cold slot page. The
/// cold payload depth includes the payload box after the slot page. Allocation
/// counts include only structural owner-placement boxes, not direct word
/// backing, attachment pages, or attached payloads.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetPlacementCandidateReport {
    /// Candidate measured by this report.
    pub candidate: RegionSetPlacementCandidate,
    /// Bytes retained inline by `ProcessHeap` for the owner handle.
    pub inline_handle_bytes: usize,
    /// Requested empty bytes behind the inline handle.
    pub empty_placement_requested_bytes: usize,
    /// Requested empty backing bytes for direct spaces.
    pub empty_direct_backing_requested_bytes: usize,
    /// Requested empty backing bytes for cold slots.
    pub empty_cold_backing_requested_bytes: usize,
    /// Structural owner-placement allocations in an empty process.
    pub empty_placement_allocations: usize,
    /// Maximum structural owner-placement allocations after every component
    /// can be inhabited.
    pub inhabited_placement_allocations: usize,
    /// Direct-word pointer dereferences from the inline handle.
    pub direct_indirection_depth: usize,
    /// Cold-slot pointer dereferences from the inline handle.
    pub cold_slot_indirection_depth: usize,
    /// Cold-payload pointer dereferences from the inline handle.
    pub cold_payload_indirection_depth: usize,
    /// `Arc` operations performed by direct projection.
    pub direct_path_arc_operations: usize,
    /// Whether the concrete composition preserves the complete semantic
    /// contract rather than only satisfying its numeric layout envelope.
    pub semantic_status: RegionSetPlacementSemanticStatus,
}

impl RegionSetPlacementCandidateReport {
    /// Requested owner bytes per empty process, including the inline handle.
    #[must_use]
    pub fn empty_owner_requested_bytes(self) -> Option<usize> {
        self.inline_handle_bytes
            .checked_add(self.empty_placement_requested_bytes)
    }

    /// Checked empty-owner requested bytes for `processes` processes.
    #[must_use]
    pub fn empty_owner_requested_bytes_for(self, processes: usize) -> Option<usize> {
        self.empty_owner_requested_bytes()?.checked_mul(processes)
    }

    /// Whether this candidate satisfies every numeric Slice 5b owner bound.
    #[must_use]
    pub const fn satisfies_numeric_slice_5b_bounds(self) -> bool {
        self.inline_handle_bytes == 8
            && self.empty_placement_requested_bytes <= 40
            && self.empty_direct_backing_requested_bytes == 0
            && self.empty_cold_backing_requested_bytes == 0
            && self.empty_placement_allocations <= 1
            && self.inhabited_placement_allocations <= 1
            && self.direct_indirection_depth <= 2
            && self.cold_slot_indirection_depth <= 3
            && self.direct_path_arc_operations == 0
    }

    /// Whether the candidate satisfies the numeric bounds and the complete
    /// semantic contract required for physical selection.
    #[must_use]
    pub const fn satisfies_slice_5b_bounds(self) -> bool {
        self.satisfies_numeric_slice_5b_bounds()
            && matches!(
                self.semantic_status,
                RegionSetPlacementSemanticStatus::CompleteSelectionContract
            )
    }
}

/// Inactive candidate that boxes the complete current semantic owner.
#[repr(transparent)]
struct BoxedSemanticRegionSetPlacement {
    owner: Box<RegionSetOwner>,
}

/// Inactive candidate with a small always-present core and lazy semantic state.
#[repr(transparent)]
struct LazySplitRegionSetPlacement {
    core: Box<LazySplitRegionSetPlacementCore>,
}

#[repr(C)]
struct LazySplitRegionSetPlacementCore {
    marker: PublicationTargetMarker,
    storage: Option<Box<LazySplitRegionSetStorage>>,
}

#[repr(C)]
struct LazySplitRegionSetStorage {
    young: DirectProcessSpace,
    old: DirectProcessSpace,
    cold: ColdAttachmentDirectory,
}

/// Layout-only compact marker. Exact domain qualification is deliberately not
/// claimed until an owner-bound scheduler scope proves the omitted domain
/// field by construction.
#[repr(C)]
struct CompactPublicationTargetMarkerLayout {
    generation: RegionOwnerGeneration,
    epoch: TermScopeEpoch,
}

/// Inactive safe composition with one box around each current component.
#[repr(transparent)]
struct CompactBoxedComponentsPlacement {
    core: Box<CompactBoxedComponentsCore>,
}

#[repr(C)]
struct CompactBoxedComponentsCore {
    marker: CompactPublicationTargetMarkerLayout,
    young: Option<Box<DirectProcessSpace>>,
    old: Option<Box<DirectProcessSpace>>,
    cold: Option<Box<ColdAttachmentDirectory>>,
}

const FIXED_DIRECT_BACKING_WORDS: usize = 64;
const FIXED_COLD_BACKING_SLOTS: usize = 64;

/// Inactive safe fixed-capacity composition. It exists to prove that the
/// numeric envelope alone is insufficient: its one backing box meets the
/// selected depths, but an arbitrary BEAM object cannot be bounded by this
/// compile-time capacity.
#[repr(transparent)]
struct CompactFixedBackingPlacement {
    core: Box<CompactFixedBackingCore>,
}

#[repr(C)]
struct CompactFixedBackingCore {
    marker: CompactPublicationTargetMarkerLayout,
    young: Option<Box<FixedDirectBacking>>,
    old: Option<Box<FixedDirectBacking>>,
    cold: Option<Box<FixedColdBacking>>,
}

#[repr(C)]
struct FixedDirectBacking {
    words: [ObjectStorageWord; FIXED_DIRECT_BACKING_WORDS],
    starts: [DirectStartShape; FIXED_DIRECT_BACKING_WORDS],
}

#[repr(C)]
struct FixedColdBacking {
    slots: [AttachmentSlotState; FIXED_COLD_BACKING_SLOTS],
}

impl RegionSetOwner {
    fn from_prototypes(
        lease: &SchedulerTermLease,
        geometry: RegionSetPrototypeGeometry,
        young: DirectProcessSpacePrototype,
        old: DirectProcessSpacePrototype,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        let young = young.build(geometry.direct_start_index)?;
        let old = old.build(geometry.direct_start_index)?;
        let cold = ColdAttachmentDirectory::new(geometry.attachment_page)?;
        let marker = lease.mint_publication_target_marker()?;
        Ok(Self {
            marker,
            young,
            old,
            cold,
        })
    }

    fn empty(
        lease: &SchedulerTermLease,
        geometry: RegionSetPrototypeGeometry,
    ) -> Result<Self, RegionSetOwnerBuildRejection> {
        Self::from_prototypes(
            lease,
            geometry,
            DirectProcessSpacePrototype::empty(),
            DirectProcessSpacePrototype::empty(),
        )
    }

    fn claim(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<PublicationTargetClaim, TermDomainClockRejection> {
        self.marker.claim(lease)
    }

    /// Capture the exact non-authoritative identity for one lexical root scan.
    ///
    /// This does not advance the term-scope epoch. The compatibility scheduler
    /// grant retains the returned identity only for its higher-ranked callback.
    ///
    /// # Errors
    ///
    /// Returns [`TermDomainClockRejection::DomainMismatch`] when `lease` belongs
    /// to another term domain.
    #[doc(hidden)]
    pub fn root_scan_identity(
        &self,
        lease: &SchedulerTermLease,
    ) -> Result<RegionRootScanIdentity, TermDomainClockRejection> {
        self.marker
            .root_scan_stamp(lease)
            .map(|stamp| RegionRootScanIdentity { stamp })
    }

    /// Shallow-validate one execution word against this exact owner identity.
    ///
    /// Validation checks term domain, owner generation, scope epoch, structural
    /// word class, and exact direct or external starting locus. It never
    /// dereferences a term field, traces an object, mutates a word, or grants
    /// collection completion, quiescence, retirement, or reuse authority.
    ///
    /// # Errors
    ///
    /// Returns the first exact identity, structure, or starting-locus mismatch.
    #[doc(hidden)]
    pub fn shallow_validate_root_word(
        &self,
        identity: &RegionRootScanIdentity,
        word: ExecutionWord,
    ) -> Result<RegionRootLocus, RegionRootValidationRejection> {
        if !self.marker.same_domain(&identity.stamp) {
            return Err(RegionRootValidationRejection::DomainMismatch);
        }
        if self.marker.generation() != identity.stamp.generation() {
            return Err(RegionRootValidationRejection::OwnerGenerationMismatch {
                owner: self.marker.generation(),
                admitted: identity.stamp.generation(),
            });
        }
        if self.marker.epoch() != identity.stamp.epoch() {
            return Err(RegionRootValidationRejection::ScopeEpochMismatch {
                owner: self.marker.epoch(),
                admitted: identity.stamp.epoch(),
            });
        }

        match word.decode().map_err(RegionRootValidationRejection::Word)? {
            DecodedExecutionWord::Small(_)
            | DecodedExecutionWord::Atom(_)
            | DecodedExecutionWord::Nil
            | DecodedExecutionWord::NonValue => Ok(RegionRootLocus::Immediate),
            DecodedExecutionWord::Direct(reference) => self
                .validate_direct(reference)
                .map(|_| RegionRootLocus::Direct)
                .map_err(map_direct_root_rejection),
            DecodedExecutionWord::External(reference) => self
                .validate_external_root(reference)
                .map(|()| RegionRootLocus::External),
        }
    }

    fn attach_unique(
        &mut self,
        lease: &SchedulerTermLease,
        candidate: UniqueAttachmentCandidate,
    ) -> Result<AttachedUnique, UniqueAttachmentRejection> {
        let Self { marker, cold, .. } = self;
        let receipt = candidate.destination_publication().nonowning_receipt();
        let fragment_identity = candidate.identity();
        let mut witness = marker
            .witness(lease)
            .map_err(UniqueAttachmentRejection::Target)?;
        let guard = lease
            .admit_publication(&mut witness, candidate.destination_publication())
            .map_err(UniqueAttachmentRejection::Guard)?;
        cold.append_unique(candidate, receipt, fragment_identity, &guard)
            .map_err(UniqueAttachmentRejection::Directory)
    }

    fn root_id(
        &self,
        attached: &AttachedUnique,
        index: usize,
    ) -> Result<RootId, AttachedProjectionRejection> {
        self.validate_attachment(attached)?
            .backing
            .root_id(index)
            .ok_or(AttachedProjectionRejection::UnknownRoot)
    }

    fn project_root_word(
        &self,
        attached: &AttachedUnique,
        root: &RootId,
    ) -> Result<ExecutionWord, AttachedProjectionRejection> {
        let payload = self.validate_attachment(attached)?;
        let resolved = payload
            .backing
            .resolve_root(root)
            .map_err(AttachedProjectionRejection::Root)?;
        ExecutionWord::external(
            external_kind(resolved.shape()),
            attached.receipt.slot.get().get(),
            resolved.packed_coordinate(),
        )
        .map_err(AttachedProjectionRejection::ExecutionWord)
    }

    fn project_attached<'owner>(
        &'owner self,
        attached: &AttachedUnique,
        word: ExecutionWord,
    ) -> Result<AttachedProjection<'owner>, AttachedProjectionRejection> {
        let payload = self.validate_attachment(attached)?;
        let DecodedExecutionWord::External(reference) = word
            .decode()
            .map_err(AttachedProjectionRejection::ExecutionWord)?
        else {
            return Err(AttachedProjectionRejection::NotExternal);
        };
        if reference.owner_slot() != attached.receipt.slot.get().get() {
            return Err(AttachedProjectionRejection::WrongWordSlot);
        }
        let shape = match reference.kind() {
            ExternalKind::Boxed => FragmentObjectShape::Tuple,
            ExternalKind::Cons => FragmentObjectShape::Cons,
        };
        let resolved = payload
            .backing
            .compact_backing()
            .resolve_packed_coordinate(reference.word_offset(), shape)
            .map_err(AttachedProjectionRejection::Compact)?;
        AttachedProjection::new(payload.backing.compact_backing(), resolved)
    }

    fn validate_attachment<'owner>(
        &'owner self,
        attached: &AttachedUnique,
    ) -> Result<&'owner AttachedUniquePayload, AttachedProjectionRejection> {
        if !self.marker.matches_receipt(&attached.receipt.target) {
            return Err(AttachedProjectionRejection::WrongTargetReceipt);
        }
        let slot = self
            .cold
            .slot(attached.receipt.slot)
            .ok_or(AttachedProjectionRejection::MissingSlot)?;
        let AttachmentSlotState::Occupied(occupied) = slot else {
            return Err(AttachedProjectionRejection::VacantSlot);
        };
        if occupied.generation != attached.receipt.generation {
            return Err(AttachedProjectionRejection::AttachmentGenerationMismatch);
        }
        let RegionAttachment::Fragment(payload) = &occupied.payload;
        if payload.backing.identity() != attached.receipt.fragment_identity {
            return Err(AttachedProjectionRejection::FragmentIdentityMismatch);
        }
        Ok(payload)
    }

    fn validate_direct(
        &self,
        reference: DirectReference,
    ) -> Result<DirectObjectLocus, DirectProjectionRejection> {
        match self
            .young
            .validate_direct(ProcessSpaceKind::Young, reference)
        {
            DirectSpaceValidation::Valid(locus) => return Ok(locus),
            DirectSpaceValidation::Rejected(rejection) => return Err(rejection),
            DirectSpaceValidation::Outside => {}
        }
        match self.old.validate_direct(ProcessSpaceKind::Old, reference) {
            DirectSpaceValidation::Valid(locus) => Ok(locus),
            DirectSpaceValidation::Rejected(rejection) => Err(rejection),
            DirectSpaceValidation::Outside => Err(DirectProjectionRejection::OutsideDirectSpaces),
        }
    }

    fn validate_external_root(
        &self,
        reference: ExternalReference,
    ) -> Result<(), RegionRootValidationRejection> {
        let slot = AttachmentSlot(
            NonZeroU32::new(reference.owner_slot())
                .expect("structural decoding rejects external owner slot zero"),
        );
        let state = self
            .cold
            .slot(slot)
            .ok_or(RegionRootValidationRejection::ExternalSlotMissing)?;
        let AttachmentSlotState::Occupied(occupied) = state else {
            return Err(RegionRootValidationRejection::ExternalSlotVacant);
        };
        let RegionAttachment::Fragment(payload) = &occupied.payload;
        let shape = match reference.kind() {
            ExternalKind::Boxed => FragmentObjectShape::Tuple,
            ExternalKind::Cons => FragmentObjectShape::Cons,
        };
        payload
            .backing
            .compact_backing()
            .resolve_packed_coordinate(reference.word_offset(), shape)
            .map(|_| ())
            .map_err(map_external_root_rejection)
    }

    fn allocation_report(
        &self,
    ) -> Result<RegionSetOwnerAllocationReport, RegionSetAccountingOverflow> {
        let young = self.young.allocation_report()?;
        let old = self.old.allocation_report()?;
        let cold = self.cold.allocation_report()?;
        let direct_requested_bytes = checked_sum([
            young.word_storage_requested_bytes,
            young.start_index_requested_bytes,
            old.word_storage_requested_bytes,
            old.start_index_requested_bytes,
        ])?;
        let cold_requested_bytes = checked_sum([
            cold.directory_requested_bytes,
            cold.page_storage_requested_bytes,
            cold.payload_requested_bytes,
            cold.fragment_backing_requested_bytes,
        ])?;
        let requested_bytes = direct_requested_bytes
            .checked_add(cold_requested_bytes)
            .ok_or(RegionSetAccountingOverflow)?;
        let requested_allocations = checked_sum([
            young.requested_allocations,
            old.requested_allocations,
            cold.requested_allocations,
        ])?;
        Ok(RegionSetOwnerAllocationReport {
            owner_inline_bytes: size_of::<Self>(),
            young,
            old,
            cold,
            direct_requested_bytes,
            cold_requested_bytes,
            requested_bytes,
            requested_allocations,
        })
    }
}

fn map_direct_root_rejection(
    rejection: DirectProjectionRejection,
) -> RegionRootValidationRejection {
    match rejection {
        DirectProjectionRejection::OutsideDirectSpaces => {
            RegionRootValidationRejection::DirectOutsideOwner
        }
        DirectProjectionRejection::NotObjectStart { .. } => {
            RegionRootValidationRejection::DirectNotObjectStart
        }
        DirectProjectionRejection::ShapeMismatch { .. } => {
            RegionRootValidationRejection::DirectShapeMismatch
        }
    }
}

fn map_external_root_rejection(
    rejection: CompactTupleConsProjectionRejection,
) -> RegionRootValidationRejection {
    match rejection {
        CompactTupleConsProjectionRejection::CoordinateOutsideBacking => {
            RegionRootValidationRejection::ExternalCoordinateOutsideBacking
        }
        CompactTupleConsProjectionRejection::NotObjectStart => {
            RegionRootValidationRejection::ExternalNotObjectStart
        }
        CompactTupleConsProjectionRejection::ShapeMismatch => {
            RegionRootValidationRejection::ExternalShapeMismatch
        }
        CompactTupleConsProjectionRejection::MalformedObject => {
            RegionRootValidationRejection::ExternalMalformedObject
        }
    }
}

impl ExecutionWordProof {
    /// Measure the inactive safe owner-placement candidates for Slice 5b.
    ///
    /// The report derives requested layout bytes from the concrete candidate
    /// compositions above. Depths and `Arc` operations are structural audits
    /// of their direct and cold projection paths. This method constructs no
    /// owner and grants no production authority.
    #[doc(hidden)]
    #[must_use]
    pub fn region_set_placement_candidate_reports(&self) -> [RegionSetPlacementCandidateReport; 4] {
        [
            RegionSetPlacementCandidateReport {
                candidate: RegionSetPlacementCandidate::BoxedSemanticPrototype,
                inline_handle_bytes: size_of::<BoxedSemanticRegionSetPlacement>(),
                empty_placement_requested_bytes: size_of::<RegionSetOwner>(),
                empty_direct_backing_requested_bytes: 0,
                empty_cold_backing_requested_bytes: 0,
                empty_placement_allocations: 1,
                inhabited_placement_allocations: 1,
                direct_indirection_depth: 2,
                cold_slot_indirection_depth: 3,
                cold_payload_indirection_depth: 4,
                direct_path_arc_operations: 0,
                semantic_status: RegionSetPlacementSemanticStatus::RetainsSemanticPrototypeOnly,
            },
            RegionSetPlacementCandidateReport {
                candidate: RegionSetPlacementCandidate::LazySplitSemanticPrototype,
                inline_handle_bytes: size_of::<LazySplitRegionSetPlacement>(),
                empty_placement_requested_bytes: size_of::<LazySplitRegionSetPlacementCore>(),
                empty_direct_backing_requested_bytes: 0,
                empty_cold_backing_requested_bytes: 0,
                empty_placement_allocations: 1,
                inhabited_placement_allocations: 2,
                direct_indirection_depth: 3,
                cold_slot_indirection_depth: 4,
                cold_payload_indirection_depth: 5,
                direct_path_arc_operations: 0,
                semantic_status: RegionSetPlacementSemanticStatus::RetainsSemanticPrototypeOnly,
            },
            RegionSetPlacementCandidateReport {
                candidate: RegionSetPlacementCandidate::CompactBoxedComponents,
                inline_handle_bytes: size_of::<CompactBoxedComponentsPlacement>(),
                empty_placement_requested_bytes: size_of::<CompactBoxedComponentsCore>(),
                empty_direct_backing_requested_bytes: 0,
                empty_cold_backing_requested_bytes: 0,
                empty_placement_allocations: 1,
                inhabited_placement_allocations: 4,
                direct_indirection_depth: 3,
                cold_slot_indirection_depth: 4,
                cold_payload_indirection_depth: 5,
                direct_path_arc_operations: 0,
                semantic_status: RegionSetPlacementSemanticStatus::CompactDomainScopeUnproven,
            },
            RegionSetPlacementCandidateReport {
                candidate: RegionSetPlacementCandidate::CompactFixedBacking,
                inline_handle_bytes: size_of::<CompactFixedBackingPlacement>(),
                empty_placement_requested_bytes: size_of::<CompactFixedBackingCore>(),
                empty_direct_backing_requested_bytes: 0,
                empty_cold_backing_requested_bytes: 0,
                empty_placement_allocations: 1,
                inhabited_placement_allocations: 1,
                direct_indirection_depth: 2,
                cold_slot_indirection_depth: 2,
                cold_payload_indirection_depth: 3,
                direct_path_arc_operations: 0,
                semantic_status:
                    RegionSetPlacementSemanticStatus::CompactDomainScopeAndScalableGrowthUnproven,
            },
        ]
    }

    /// Run a migration proof with one empty RegionSet owner.
    ///
    /// The owner exists only inside the higher-ranked callback, cannot escape,
    /// and is never installed in [`crate::Term`] or `dreamvm_gc::ProcessHeap`.
    /// Its marker issues one initial lexical scope epoch. Root-scan identity
    /// capture does not advance that epoch.
    ///
    /// # Errors
    ///
    /// Returns a term-domain clock rejection when the lease can no longer mint
    /// the private owner marker.
    #[doc(hidden)]
    pub fn with_empty_region_set_owner<R>(
        &self,
        lease: &SchedulerTermLease,
        run: impl for<'owner> FnOnce(&'owner mut RegionSetOwner) -> R,
    ) -> Result<R, TermDomainClockRejection> {
        let geometry = RegionSetPrototypeGeometry::new(
            NonZeroUsize::MIN,
            DirectStartIndexPrototype::DenseBytePerWord,
        )
        .expect("one attachment slot has valid geometry");
        let mut owner =
            RegionSetOwner::empty(lease, geometry).map_err(|rejection| match rejection {
                RegionSetOwnerBuildRejection::TermDomain(rejection) => rejection,
                RegionSetOwnerBuildRejection::DirectSpace(_)
                | RegionSetOwnerBuildRejection::AttachmentGeometry(_) => {
                    unreachable!("the fixed empty proof geometry is valid")
                }
            })?;
        Ok(run(&mut owner))
    }
}

const fn external_kind(shape: FragmentObjectShape) -> ExternalKind {
    match shape {
        FragmentObjectShape::Tuple => ExternalKind::Boxed,
        FragmentObjectShape::Cons => ExternalKind::Cons,
    }
}

/// Move-only thread-bound authority proving one completed unique attachment.
///
/// The capability owns no backing and keeps neither its RegionSet owner nor
/// its term domain alive. All operations remain private to `dreamvm-term` and
/// require the exact live owner again.
#[doc(hidden)]
#[must_use = "an attached capability must remain paired with its RegionSet owner"]
pub struct AttachedUnique {
    receipt: AttachedPublicationReceipt,
    _thread_bound: PhantomData<Rc<()>>,
}

struct AttachedPublicationReceipt {
    target: PublicationTargetReceipt,
    slot: AttachmentSlot,
    generation: AttachmentGeneration,
    fragment_identity: UniqueFragmentIdentity,
}

/// Owner-borrowed projection of one validated attached tuple or cons object.
///
/// This opaque proof type has no public constructor or methods. Its lifetime
/// prevents a projection from escaping the RegionSet owner that retains the
/// backing, while its thread-bound marker prevents cross-thread escape.
#[doc(hidden)]
pub struct AttachedProjection<'owner> {
    backing: &'owner CompactTupleConsBackingV1,
    fields: &'owner [FragmentStorageWord],
    resolved: ResolvedCompactTupleConsRoot,
    _thread_bound: PhantomData<Rc<()>>,
}

impl<'owner> AttachedProjection<'owner> {
    fn new(
        backing: &'owner CompactTupleConsBackingV1,
        resolved: ResolvedCompactTupleConsRoot,
    ) -> Result<Self, AttachedProjectionRejection> {
        let fields = backing
            .object_fields(resolved)
            .map_err(AttachedProjectionRejection::Compact)?;
        Ok(Self {
            backing,
            fields,
            resolved,
            _thread_bound: PhantomData,
        })
    }

    fn scan_fields(&self) -> AttachedFieldScan<'owner> {
        AttachedFieldScan {
            backing: self.backing,
            words: self.fields.iter(),
        }
    }
}

struct AttachedFieldScan<'owner> {
    backing: &'owner CompactTupleConsBackingV1,
    words: core::slice::Iter<'owner, FragmentStorageWord>,
}

enum AttachedField<'owner> {
    Small(i64),
    Atom(u32),
    Nil,
    Local(AttachedProjection<'owner>),
}

impl<'owner> Iterator for AttachedFieldScan<'owner> {
    type Item = Result<AttachedField<'owner>, AttachedProjectionRejection>;

    fn next(&mut self) -> Option<Self::Item> {
        let word = *self.words.next()?;
        Some(match word.decode() {
            Ok(DecodedFragmentStorageWord::Small(value)) => Ok(AttachedField::Small(value)),
            Ok(DecodedFragmentStorageWord::Atom(index)) => Ok(AttachedField::Atom(index)),
            Ok(DecodedFragmentStorageWord::Nil) => Ok(AttachedField::Nil),
            Ok(DecodedFragmentStorageWord::Local(reference)) => self
                .backing
                .resolve_reference(reference)
                .map_err(AttachedProjectionRejection::Compact)
                .and_then(|resolved| AttachedProjection::new(self.backing, resolved))
                .map(AttachedField::Local),
            Ok(DecodedFragmentStorageWord::Header(_)) => {
                Err(AttachedProjectionRejection::UnexpectedFieldWord)
            }
            Err(error) => Err(AttachedProjectionRejection::FragmentWord(error)),
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.words.size_hint()
    }
}

impl ExactSizeIterator for AttachedFieldScan<'_> {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UniqueAttachmentRejection {
    Target(TermDomainClockRejection),
    Guard(TermPublicationGuardRejection),
    Directory(AttachmentDirectoryRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachedProjectionRejection {
    WrongTargetReceipt,
    MissingSlot,
    VacantSlot,
    AttachmentGenerationMismatch,
    FragmentIdentityMismatch,
    UnknownRoot,
    Root(RootResolutionRejection),
    NotExternal,
    WrongWordSlot,
    Compact(CompactTupleConsProjectionRejection),
    ExecutionWord(ExecutionWordError),
    FragmentWord(FragmentStorageWordError),
    UnexpectedFieldWord,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RegionSetOwnerBuildRejection {
    DirectSpace(DirectProcessSpaceRejection),
    AttachmentGeometry(AttachmentGeometryRejection),
    TermDomain(TermDomainClockRejection),
}

impl From<DirectProcessSpaceRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: DirectProcessSpaceRejection) -> Self {
        Self::DirectSpace(rejection)
    }
}

impl From<AttachmentGeometryRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: AttachmentGeometryRejection) -> Self {
        Self::AttachmentGeometry(rejection)
    }
}

impl From<TermDomainClockRejection> for RegionSetOwnerBuildRejection {
    fn from(rejection: TermDomainClockRejection) -> Self {
        Self::TermDomain(rejection)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetPrototypeGeometry {
    attachment_page: AttachmentPageGeometry,
    direct_start_index: DirectStartIndexPrototype,
}

impl RegionSetPrototypeGeometry {
    fn new(
        attachment_slots_per_page: NonZeroUsize,
        direct_start_index: DirectStartIndexPrototype,
    ) -> Result<Self, AttachmentGeometryRejection> {
        Ok(Self {
            attachment_page: AttachmentPageGeometry::new(attachment_slots_per_page)?,
            direct_start_index,
        })
    }
}

/// Replaceable O(1) index prototype, not a selected production layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectStartIndexPrototype {
    DenseBytePerWord,
}

#[derive(Debug)]
struct DirectProcessSpacePrototype {
    words: Vec<ObjectStorageWord>,
    starts: Vec<DirectStartShape>,
}

impl DirectProcessSpacePrototype {
    fn empty() -> Self {
        Self {
            words: Vec::new(),
            starts: Vec::new(),
        }
    }

    fn new(words: Vec<ObjectStorageWord>, starts: Vec<DirectStartShape>) -> Self {
        Self { words, starts }
    }

    fn build(
        self,
        prototype: DirectStartIndexPrototype,
    ) -> Result<DirectProcessSpace, DirectProcessSpaceRejection> {
        if self.words.len() != self.starts.len() {
            return Err(DirectProcessSpaceRejection::IndexLengthMismatch {
                word_count: self.words.len(),
                index_count: self.starts.len(),
            });
        }
        validate_direct_starts(&self.words, &self.starts)?;
        Ok(DirectProcessSpace {
            words: self.words.into_boxed_slice(),
            starts: DirectStartIndex::from_prototype(prototype, self.starts),
        })
    }
}

#[derive(Debug)]
struct DirectProcessSpace {
    words: Box<[ObjectStorageWord]>,
    starts: DirectStartIndex,
}

impl DirectProcessSpace {
    fn validate_direct(
        &self,
        space: ProcessSpaceKind,
        reference: DirectReference,
    ) -> DirectSpaceValidation {
        let Some(word_index) = self.word_index(reference.address()) else {
            return DirectSpaceValidation::Outside;
        };
        let Some(shape) = self.starts.shape(word_index) else {
            return DirectSpaceValidation::Rejected(DirectProjectionRejection::NotObjectStart {
                space,
                word_index,
            });
        };
        if shape.kind() != reference.kind() {
            return DirectSpaceValidation::Rejected(DirectProjectionRejection::ShapeMismatch {
                space,
                word_index,
                indexed: shape.kind(),
                encoded: reference.kind(),
            });
        }
        DirectSpaceValidation::Valid(DirectObjectLocus {
            space,
            word_index,
            kind: shape.kind(),
        })
    }

    fn word_index(&self, address: u64) -> Option<usize> {
        if self.words.is_empty() {
            return None;
        }
        let base = u64::try_from(self.words.as_ptr().addr()).ok()?;
        let bytes = u64::try_from(self.words.len())
            .ok()?
            .checked_mul(u64::try_from(size_of::<ObjectStorageWord>()).ok()?)?;
        let end = base.checked_add(bytes)?;
        if !(base..end).contains(&address) {
            return None;
        }
        let byte_offset = address.checked_sub(base)?;
        let word_bytes = u64::try_from(size_of::<ObjectStorageWord>()).ok()?;
        if byte_offset % word_bytes != 0 {
            return None;
        }
        usize::try_from(byte_offset / word_bytes).ok()
    }

    fn allocation_report(
        &self,
    ) -> Result<DirectSpaceAllocationReport, RegionSetAccountingOverflow> {
        let word_storage_requested_bytes =
            requested_slice_bytes::<ObjectStorageWord>(self.words.len())?;
        let start_index_requested_bytes = self.starts.requested_bytes()?;
        let requested_allocations = usize::from(!self.words.is_empty())
            .checked_add(self.starts.requested_allocations())
            .ok_or(RegionSetAccountingOverflow)?;
        Ok(DirectSpaceAllocationReport {
            word_count: self.words.len(),
            indexed_word_count: self.starts.len(),
            word_storage_requested_bytes,
            start_index_requested_bytes,
            requested_allocations,
        })
    }
}

#[derive(Debug)]
enum DirectStartIndex {
    PrototypeDenseByte(Box<[DirectStartShape]>),
}

impl DirectStartIndex {
    fn from_prototype(prototype: DirectStartIndexPrototype, starts: Vec<DirectStartShape>) -> Self {
        match prototype {
            DirectStartIndexPrototype::DenseBytePerWord => {
                Self::PrototypeDenseByte(starts.into_boxed_slice())
            }
        }
    }

    fn shape(&self, word_index: usize) -> Option<DirectObjectShape> {
        match self {
            Self::PrototypeDenseByte(starts) => starts.get(word_index).copied()?.object_shape(),
        }
    }

    fn len(&self) -> usize {
        match self {
            Self::PrototypeDenseByte(starts) => starts.len(),
        }
    }

    fn requested_bytes(&self) -> Result<usize, RegionSetAccountingOverflow> {
        match self {
            Self::PrototypeDenseByte(starts) => {
                requested_slice_bytes::<DirectStartShape>(starts.len())
            }
        }
    }

    fn requested_allocations(&self) -> usize {
        usize::from(self.len() != 0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum DirectStartShape {
    None,
    Boxed,
    Cons,
}

impl DirectStartShape {
    const fn object_shape(self) -> Option<DirectObjectShape> {
        match self {
            Self::None => None,
            Self::Boxed => Some(DirectObjectShape::Boxed),
            Self::Cons => Some(DirectObjectShape::Cons),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectObjectShape {
    Boxed,
    Cons,
}

impl DirectObjectShape {
    const fn kind(self) -> DirectKind {
        match self {
            Self::Boxed => DirectKind::Boxed,
            Self::Cons => DirectKind::Cons,
        }
    }
}

fn validate_direct_starts(
    words: &[ObjectStorageWord],
    starts: &[DirectStartShape],
) -> Result<(), DirectProcessSpaceRejection> {
    let owner_words =
        u64::try_from(words.len()).map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?;
    let mut occupied_until = 0_usize;
    for (word_index, shape) in starts.iter().copied().enumerate() {
        let Some(shape) = shape.object_shape() else {
            continue;
        };
        if word_index < occupied_until {
            return Err(DirectProcessSpaceRejection::OverlappingObjectStart {
                word_index,
                occupied_until,
            });
        }
        let end = match shape {
            DirectObjectShape::Boxed => {
                let Ok(ObjectStorageControl::Header(header)) = words[word_index].decode_control()
                else {
                    return Err(DirectProcessSpaceRejection::BoxedStartWithoutHeader {
                        word_index,
                    });
                };
                usize::try_from(
                    header
                        .checked_end_word(
                            u64::try_from(word_index)
                                .map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?,
                            owner_words,
                        )
                        .map_err(|_| DirectProcessSpaceRejection::ObjectOutsideSpace {
                            word_index,
                        })?,
                )
                .map_err(|_| DirectProcessSpaceRejection::ArithmeticOverflow)?
            }
            DirectObjectShape::Cons => word_index
                .checked_add(2)
                .filter(|end| *end <= words.len())
                .ok_or(DirectProcessSpaceRejection::ObjectOutsideSpace { word_index })?,
        };
        occupied_until = end;
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectProcessSpaceRejection {
    IndexLengthMismatch {
        word_count: usize,
        index_count: usize,
    },
    OverlappingObjectStart {
        word_index: usize,
        occupied_until: usize,
    },
    BoxedStartWithoutHeader {
        word_index: usize,
    },
    ObjectOutsideSpace {
        word_index: usize,
    },
    ArithmeticOverflow,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessSpaceKind {
    Young,
    Old,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectObjectLocus {
    space: ProcessSpaceKind,
    word_index: usize,
    kind: DirectKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectProjectionRejection {
    OutsideDirectSpaces,
    NotObjectStart {
        space: ProcessSpaceKind,
        word_index: usize,
    },
    ShapeMismatch {
        space: ProcessSpaceKind,
        word_index: usize,
        indexed: DirectKind,
        encoded: DirectKind,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DirectSpaceValidation {
    Outside,
    Valid(DirectObjectLocus),
    Rejected(DirectProjectionRejection),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentPageGeometry {
    slots_per_page: NonZeroUsize,
}

impl AttachmentPageGeometry {
    fn new(slots_per_page: NonZeroUsize) -> Result<Self, AttachmentGeometryRejection> {
        if slots_per_page.get()
            > usize::try_from(MAX_EXECUTION_EXTERNAL_OWNER_SLOT)
                .map_err(|_| AttachmentGeometryRejection::SlotCountOutOfRange)?
        {
            return Err(AttachmentGeometryRejection::SlotCountOutOfRange);
        }
        requested_slice_bytes::<AttachmentSlotState>(slots_per_page.get())
            .map_err(|_| AttachmentGeometryRejection::RequestedBytesOverflow)?;
        Ok(Self { slots_per_page })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentGeometryRejection {
    SlotCountOutOfRange,
    RequestedBytesOverflow,
}

#[derive(Debug)]
struct ColdAttachmentDirectory {
    geometry: AttachmentPageGeometry,
    next_slot: AttachmentSlotCursor,
    pages: Vec<Box<[AttachmentSlotState]>>,
}

impl ColdAttachmentDirectory {
    fn new(geometry: AttachmentPageGeometry) -> Result<Self, AttachmentGeometryRejection> {
        requested_slice_bytes::<AttachmentSlotState>(geometry.slots_per_page.get())
            .map_err(|_| AttachmentGeometryRejection::RequestedBytesOverflow)?;
        Ok(Self {
            geometry,
            next_slot: AttachmentSlotCursor::new(),
            pages: Vec::new(),
        })
    }

    fn append_unique(
        &mut self,
        candidate: UniqueAttachmentCandidate,
        target: PublicationTargetReceipt,
        fragment_identity: UniqueFragmentIdentity,
        guard: &TermPublicationGuard<'_, '_>,
    ) -> Result<AttachedUnique, AttachmentDirectoryRejection> {
        let slot = self
            .next_slot
            .peek()
            .ok_or(AttachmentDirectoryRejection::SlotExhausted)?;
        let mut committed_slot_cursor = self.next_slot;
        if committed_slot_cursor.issue() != Some(slot) {
            return Err(AttachmentDirectoryRejection::SlotExhausted);
        }

        let zero_based = usize::try_from(slot.get().get() - 1)
            .map_err(|_| AttachmentDirectoryRejection::CapacityOverflow)?;
        let page_index = zero_based / self.geometry.slots_per_page.get();
        let slot_index = zero_based % self.geometry.slots_per_page.get();
        if page_index > self.pages.len() {
            return Err(AttachmentDirectoryRejection::CapacityOverflow);
        }

        let mut prepared_page = if page_index == self.pages.len() {
            inject_attachment_failure(AttachmentFaultPoint::PageAllocation)?;
            self.pages
                .try_reserve_exact(1)
                .map_err(|_| AttachmentDirectoryRejection::AllocationFailed)?;
            Some(self.allocate_vacant_page()?)
        } else {
            None
        };

        let state = match prepared_page.as_deref() {
            Some(page) => page.get(slot_index),
            None => self
                .pages
                .get(page_index)
                .and_then(|page| page.get(slot_index)),
        }
        .ok_or(AttachmentDirectoryRejection::CapacityOverflow)?;
        let AttachmentSlotState::Vacant(vacant) = state else {
            return Err(AttachmentDirectoryRejection::SlotNotVacant);
        };
        let mut next_generation = vacant.next_generation;
        let generation = next_generation
            .issue()
            .ok_or(AttachmentDirectoryRejection::GenerationExhausted)?;

        inject_attachment_failure(AttachmentFaultPoint::PayloadAllocation)?;
        let mut backing = candidate.into_backing();
        backing
            .prepare_unique_attachment()
            .map_err(AttachmentDirectoryRejection::ManifestTransition)?;
        let payload = RegionAttachment::Fragment(Box::new(AttachedUniquePayload { backing }));
        let occupied = AttachmentSlotState::Occupied(OccupiedAttachmentSlot {
            generation,
            next_generation,
            payload,
        });
        let receipt = AttachedPublicationReceipt {
            target,
            slot,
            generation,
            fragment_identity,
        };

        inject_attachment_failure(AttachmentFaultPoint::Publication)?;
        if let Some(mut page) = prepared_page.take() {
            let target = page
                .get_mut(slot_index)
                .ok_or(AttachmentDirectoryRejection::CapacityOverflow)?;
            *target = occupied;
            self.pages.push(page);
        } else {
            let target = self
                .pages
                .get_mut(page_index)
                .and_then(|page| page.get_mut(slot_index))
                .ok_or(AttachmentDirectoryRejection::CapacityOverflow)?;
            if !matches!(target, AttachmentSlotState::Vacant(_)) {
                return Err(AttachmentDirectoryRejection::SlotNotVacant);
            }
            *target = occupied;
        }
        self.next_slot = committed_slot_cursor;
        inject_postpublication_guard_accounting_fault(guard);
        Ok(AttachedUnique {
            receipt,
            _thread_bound: PhantomData,
        })
    }

    fn allocate_vacant_page(
        &self,
    ) -> Result<Box<[AttachmentSlotState]>, AttachmentDirectoryRejection> {
        let slot_count = self.geometry.slots_per_page.get();
        let mut page = Vec::new();
        page.try_reserve_exact(slot_count)
            .map_err(|_| AttachmentDirectoryRejection::AllocationFailed)?;
        for _ in 0..slot_count {
            page.push(AttachmentSlotState::Vacant(VacantAttachmentSlot::new()));
        }
        Ok(page.into_boxed_slice())
    }

    fn slot(&self, slot: AttachmentSlot) -> Option<&AttachmentSlotState> {
        let zero_based = usize::try_from(slot.get().get().checked_sub(1)?).ok()?;
        let page_index = zero_based / self.geometry.slots_per_page.get();
        let slot_index = zero_based % self.geometry.slots_per_page.get();
        self.pages.get(page_index)?.get(slot_index)
    }

    fn allocation_report(
        &self,
    ) -> Result<ColdDirectoryAllocationReport, RegionSetAccountingOverflow> {
        let directory_requested_bytes =
            requested_slice_bytes::<Box<[AttachmentSlotState]>>(self.pages.capacity())?;
        let page_storage_requested_bytes = self.pages.iter().try_fold(0_usize, |total, page| {
            total
                .checked_add(requested_slice_bytes::<AttachmentSlotState>(page.len())?)
                .ok_or(RegionSetAccountingOverflow)
        })?;
        let slot_capacity = self.pages.iter().try_fold(0_usize, |total, page| {
            total
                .checked_add(page.len())
                .ok_or(RegionSetAccountingOverflow)
        })?;
        let mut occupied_slots = 0_usize;
        let mut payload_requested_bytes = 0_usize;
        let mut fragment_backing_requested_bytes = 0_usize;
        let mut fragment_backing_requested_allocations = 0_usize;
        for slot in self.pages.iter().flatten() {
            let AttachmentSlotState::Occupied(occupied) = slot else {
                continue;
            };
            let RegionAttachment::Fragment(payload) = &occupied.payload;
            occupied_slots = occupied_slots
                .checked_add(1)
                .ok_or(RegionSetAccountingOverflow)?;
            payload_requested_bytes = payload_requested_bytes
                .checked_add(size_of::<AttachedUniquePayload>())
                .ok_or(RegionSetAccountingOverflow)?;
            fragment_backing_requested_bytes = fragment_backing_requested_bytes
                .checked_add(
                    usize::try_from(payload.backing.retained_requested_bytes())
                        .map_err(|_| RegionSetAccountingOverflow)?,
                )
                .ok_or(RegionSetAccountingOverflow)?;
            fragment_backing_requested_allocations = fragment_backing_requested_allocations
                .checked_add(
                    usize::try_from(payload.backing.retained_requested_allocations())
                        .map_err(|_| RegionSetAccountingOverflow)?,
                )
                .ok_or(RegionSetAccountingOverflow)?;
        }
        let directory_allocations = usize::from(self.pages.capacity() != 0);
        let page_allocations = self.pages.len();
        let payload_allocations = occupied_slots;
        let requested_allocations = checked_sum([
            directory_allocations,
            page_allocations,
            payload_allocations,
            fragment_backing_requested_allocations,
        ])?;
        Ok(ColdDirectoryAllocationReport {
            page_count: self.pages.len(),
            slot_capacity,
            occupied_slots,
            directory_requested_bytes,
            page_storage_requested_bytes,
            payload_requested_bytes,
            fragment_backing_requested_bytes,
            directory_allocations,
            page_allocations,
            payload_allocations,
            fragment_backing_requested_allocations,
            requested_allocations,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentDirectoryRejection {
    SlotExhausted,
    GenerationExhausted,
    SlotNotVacant,
    CapacityOverflow,
    AllocationFailed,
    ManifestTransition(ManifestAttachmentTransitionRejection),
    InjectedFailure,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentFaultPoint {
    PageAllocation,
    PayloadAllocation,
    Publication,
    GuardAccountingCorruption,
    GuardAccountingPoison,
}

#[cfg(test)]
std::thread_local! {
    static ATTACHMENT_FAULT: std::cell::Cell<Option<AttachmentFaultPoint>> = const {
        std::cell::Cell::new(None)
    };
}

#[cfg(test)]
fn arm_attachment_fault(point: AttachmentFaultPoint) {
    ATTACHMENT_FAULT.with(|fault| {
        assert!(
            fault.replace(Some(point)).is_none(),
            "attachment fault already armed"
        );
    });
}

#[cfg(test)]
fn inject_attachment_failure(
    point: AttachmentFaultPoint,
) -> Result<(), AttachmentDirectoryRejection> {
    ATTACHMENT_FAULT.with(|fault| {
        if fault.get() == Some(point) {
            fault.set(None);
            Err(AttachmentDirectoryRejection::InjectedFailure)
        } else {
            Ok(())
        }
    })
}

#[cfg(test)]
fn inject_postpublication_guard_accounting_fault(guard: &TermPublicationGuard<'_, '_>) {
    ATTACHMENT_FAULT.with(|fault| match fault.get() {
        Some(AttachmentFaultPoint::GuardAccountingCorruption) => {
            fault.set(None);
            guard.corrupt_release_accounting_for_test();
        }
        Some(AttachmentFaultPoint::GuardAccountingPoison) => {
            fault.set(None);
            guard.poison_control_for_test();
        }
        _ => {}
    });
}

#[cfg(not(test))]
const fn inject_attachment_failure(
    _point: AttachmentFaultPoint,
) -> Result<(), AttachmentDirectoryRejection> {
    Ok(())
}

#[cfg(not(test))]
fn inject_postpublication_guard_accounting_fault(_guard: &TermPublicationGuard<'_, '_>) {}

#[derive(Debug)]
enum AttachmentSlotState {
    Vacant(VacantAttachmentSlot),
    Occupied(OccupiedAttachmentSlot),
}

#[derive(Debug)]
struct VacantAttachmentSlot {
    next_generation: AttachmentGenerationCursor,
}

impl VacantAttachmentSlot {
    fn new() -> Self {
        Self {
            next_generation: AttachmentGenerationCursor::new(),
        }
    }
}

/// Closed slot payload published only by the guarded append transaction.
#[derive(Debug)]
struct OccupiedAttachmentSlot {
    generation: AttachmentGeneration,
    next_generation: AttachmentGenerationCursor,
    payload: RegionAttachment,
}

#[derive(Debug)]
enum RegionAttachment {
    Fragment(Box<AttachedUniquePayload>),
}

#[derive(Debug)]
struct AttachedUniquePayload {
    backing: SealedFragmentBacking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentSlot(NonZeroU32);

impl AttachmentSlot {
    const fn get(self) -> NonZeroU32 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentSlotCursor {
    Next(NonZeroU32),
    Exhausted,
}

impl AttachmentSlotCursor {
    fn new() -> Self {
        Self::Next(NonZeroU32::MIN)
    }

    #[cfg(test)]
    fn starting_at(next: NonZeroU32) -> Self {
        assert!(next.get() <= MAX_EXECUTION_EXTERNAL_OWNER_SLOT);
        Self::Next(next)
    }

    const fn peek(self) -> Option<AttachmentSlot> {
        match self {
            Self::Next(next) => Some(AttachmentSlot(next)),
            Self::Exhausted => None,
        }
    }

    fn issue(&mut self) -> Option<AttachmentSlot> {
        let current = self.peek()?;
        *self = if current.get().get() == MAX_EXECUTION_EXTERNAL_OWNER_SLOT {
            Self::Exhausted
        } else {
            Self::Next(
                NonZeroU32::new(current.get().get().checked_add(1)?)
                    .expect("a checked increment of a nonzero slot stays nonzero"),
            )
        };
        Some(current)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AttachmentGeneration(NonZeroU64);

impl AttachmentGeneration {
    const fn get(self) -> NonZeroU64 {
        self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AttachmentGenerationCursor {
    Next(NonZeroU64),
    Exhausted,
}

impl AttachmentGenerationCursor {
    fn new() -> Self {
        Self::Next(NonZeroU64::MIN)
    }

    #[cfg(test)]
    fn starting_at(next: NonZeroU64) -> Self {
        Self::Next(next)
    }

    const fn peek(self) -> Option<AttachmentGeneration> {
        match self {
            Self::Next(next) => Some(AttachmentGeneration(next)),
            Self::Exhausted => None,
        }
    }

    fn issue(&mut self) -> Option<AttachmentGeneration> {
        let current = self.peek()?;
        *self = match current.get().get().checked_add(1).and_then(NonZeroU64::new) {
            Some(next) => Self::Next(next),
            None => Self::Exhausted,
        };
        Some(current)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct DirectSpaceAllocationReport {
    word_count: usize,
    indexed_word_count: usize,
    word_storage_requested_bytes: usize,
    start_index_requested_bytes: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ColdDirectoryAllocationReport {
    page_count: usize,
    slot_capacity: usize,
    occupied_slots: usize,
    directory_requested_bytes: usize,
    page_storage_requested_bytes: usize,
    payload_requested_bytes: usize,
    fragment_backing_requested_bytes: usize,
    directory_allocations: usize,
    page_allocations: usize,
    payload_allocations: usize,
    fragment_backing_requested_allocations: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetOwnerAllocationReport {
    owner_inline_bytes: usize,
    young: DirectSpaceAllocationReport,
    old: DirectSpaceAllocationReport,
    cold: ColdDirectoryAllocationReport,
    direct_requested_bytes: usize,
    cold_requested_bytes: usize,
    requested_bytes: usize,
    requested_allocations: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct RegionSetAccountingOverflow;

fn requested_slice_bytes<T>(len: usize) -> Result<usize, RegionSetAccountingOverflow> {
    len.checked_mul(size_of::<T>())
        .ok_or(RegionSetAccountingOverflow)
}

fn checked_sum<const N: usize>(values: [usize; N]) -> Result<usize, RegionSetAccountingOverflow> {
    values.into_iter().try_fold(0_usize, |total, value| {
        total.checked_add(value).ok_or(RegionSetAccountingOverflow)
    })
}

#[cfg(test)]
mod tests {
    use core::mem::align_of;
    use core::ptr::NonNull;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Weak};

    use proptest::prelude::*;

    use super::*;
    use crate::external_manifest::{ExternalManifestDomain, ExternalManifestVmOwner};
    use crate::{
        DecodedExecutionWord, ExecutionWordProof, FragmentAttachmentDestinationClaim,
        FragmentObjectStart, FragmentReferenceKind, FragmentRootLocation, FragmentRootShape,
        FragmentStorageSealCandidate, FragmentVmDomain, FragmentVmOwner, ObjectKind, SegmentId,
        StructuralFragmentSegment, TermDomainOwner, VmIdentityDomain, VmIdentityRuntimeOwner,
        WordCount, WordOffset, execution_word_proof,
    };

    fn domain() -> (VmIdentityRuntimeOwner, TermDomainOwner, SchedulerTermLease) {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        (runtime_owner, owner, lease)
    }

    fn geometry(slots_per_page: usize) -> RegionSetPrototypeGeometry {
        RegionSetPrototypeGeometry::new(
            NonZeroUsize::new(slots_per_page).unwrap(),
            DirectStartIndexPrototype::DenseBytePerWord,
        )
        .unwrap()
    }

    struct AttachmentContext {
        _runtime_owner: VmIdentityRuntimeOwner,
        term_owner: TermDomainOwner,
        lease: SchedulerTermLease,
        _manifest_owner: ExternalManifestVmOwner,
        manifest_domain: ExternalManifestDomain,
        _fragment_owner: FragmentVmOwner,
        fragment_domain: FragmentVmDomain,
    }

    impl AttachmentContext {
        fn new() -> Self {
            let vm = VmIdentityDomain::new();
            let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
            let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            let (manifest_owner, manifest_domain) =
                ExternalManifestVmOwner::new(vm.clone()).unwrap();
            let (fragment_owner, fragment_domain) =
                FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
            Self {
                _runtime_owner: runtime_owner,
                term_owner,
                lease,
                _manifest_owner: manifest_owner,
                manifest_domain,
                _fragment_owner: fragment_owner,
                fragment_domain,
            }
        }

        fn empty_owner(&self, slots_per_page: usize) -> RegionSetOwner {
            RegionSetOwner::empty(&self.lease, geometry(slots_per_page)).unwrap()
        }

        fn candidate(
            &self,
            owner: &RegionSetOwner,
            segments: Vec<StructuralFragmentSegment>,
            roots: Vec<FragmentRootLocation>,
        ) -> (UniqueAttachmentCandidate, Weak<()>) {
            let proof = execution_word_proof();
            let mut structural: FragmentStorageSealCandidate =
                proof.fragment_storage_seal_candidate(segments, roots);
            let probe = Arc::new(());
            let weak = Arc::downgrade(&probe);
            structural.install_drop_probe(probe);
            let (storage, _report) = structural.seal().unwrap().into_parts();
            let manifest = self.fragment_domain.empty_tuple_cons_manifest().unwrap();
            let sealed = self
                .fragment_domain
                .begin_tuple_cons(storage, manifest)
                .unwrap()
                .seal()
                .unwrap();
            let destination = FragmentAttachmentDestinationClaim::from_publication_target(
                owner.claim(&self.lease).unwrap(),
            );
            let transit = sealed.into_transit(destination.clone()).unwrap();
            let ticket = transit.ticket();
            (transit.admit(ticket, destination).unwrap(), weak)
        }

        fn simple_candidate(
            &self,
            owner: &RegionSetOwner,
        ) -> (UniqueAttachmentCandidate, Weak<()>) {
            let proof = execution_word_proof();
            let segment = SegmentId::new(1).unwrap();
            let offset = WordOffset::new(0).unwrap();
            let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
            let starts = vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)];
            let segment = proof.structural_fragment_segment(
                segment,
                WordCount::new(1).unwrap(),
                words,
                starts,
            );
            let root = proof.fragment_root_location(
                FragmentRootShape::Boxed,
                SegmentId::new(1).unwrap(),
                offset,
            );
            self.candidate(owner, vec![segment], vec![root])
        }

        fn graph_candidate(&self, owner: &RegionSetOwner) -> (UniqueAttachmentCandidate, Weak<()>) {
            let proof = execution_word_proof();
            let first = SegmentId::new(1).unwrap();
            let second = SegmentId::new(2).unwrap();
            let outer = WordOffset::new(0).unwrap();
            let inner = WordOffset::new(5).unwrap();
            let cons = WordOffset::new(0).unwrap();
            let first_words = vec![
                proof.fragment_header(ObjectKind::Tuple, 4).unwrap(),
                proof.fragment_small(11).unwrap(),
                proof.fragment_atom(7).unwrap(),
                proof.fragment_local(FragmentReferenceKind::Cons, second, cons),
                proof.fragment_local(FragmentReferenceKind::Boxed, first, inner),
                proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
                proof.fragment_nil(),
            ];
            let first_starts: Vec<FragmentObjectStart> = vec![
                proof.fragment_object_start(outer, FragmentObjectShape::Tuple),
                proof.fragment_object_start(inner, FragmentObjectShape::Tuple),
            ];
            let second_words = vec![
                proof.fragment_nil(),
                proof.fragment_local(FragmentReferenceKind::Boxed, first, inner),
            ];
            let second_starts = vec![proof.fragment_object_start(cons, FragmentObjectShape::Cons)];
            let segments = vec![
                proof.structural_fragment_segment(
                    first,
                    WordCount::new(7).unwrap(),
                    first_words,
                    first_starts,
                ),
                proof.structural_fragment_segment(
                    second,
                    WordCount::new(2).unwrap(),
                    second_words,
                    second_starts,
                ),
            ];
            let roots = vec![
                proof.fragment_root_location(FragmentRootShape::Boxed, first, outer),
                proof.fragment_root_location(FragmentRootShape::Cons, second, cons),
            ];
            self.candidate(owner, segments, roots)
        }
    }

    #[derive(Default)]
    struct AttachmentReferenceModel {
        candidates: u64,
        published: u64,
        retired: u64,
    }

    impl AttachmentReferenceModel {
        fn admit_candidate(&mut self) {
            self.candidates += 1;
        }

        fn publish(&mut self) {
            self.published += 1;
        }

        fn retire_unpublished(&mut self) {
            self.retired += 1;
        }

        fn owner_teardown(&mut self) {
            self.retired += self.published;
            self.published = 0;
        }

        fn assert_matches(&self, snapshot: crate::FragmentLifecycleSnapshot) {
            assert_eq!(snapshot.builds, self.candidates);
            assert_eq!(snapshot.live_registrations, self.published);
            assert_eq!(snapshot.retirements, self.retired);
            assert_eq!(self.candidates, self.published + self.retired);
        }
    }

    fn direct_reference(
        proof: &ExecutionWordProof,
        space: &DirectProcessSpace,
        word_index: usize,
        kind: DirectKind,
    ) -> DirectReference {
        let pointer = NonNull::from(&space.words[word_index]);
        let word = proof.direct(pointer, kind).unwrap();
        let DecodedExecutionWord::Direct(reference) = proof.classify(word).unwrap() else {
            unreachable!("the proof minted a direct word")
        };
        reference
    }

    fn populated_owner(lease: &SchedulerTermLease) -> RegionSetOwner {
        let proof = execution_word_proof();
        let young = DirectProcessSpacePrototype::new(
            vec![
                proof.object_header(ObjectKind::Tuple, 1).unwrap(),
                proof.execution_storage(proof.nil()),
                proof.free(),
            ],
            vec![
                DirectStartShape::Boxed,
                DirectStartShape::None,
                DirectStartShape::None,
            ],
        );
        let old = DirectProcessSpacePrototype::new(
            vec![
                proof.execution_storage(proof.nil()),
                proof.execution_storage(proof.nil()),
            ],
            vec![DirectStartShape::Cons, DirectStartShape::None],
        );
        RegionSetOwner::from_prototypes(lease, geometry(3), young, old).unwrap()
    }

    #[test]
    fn root_scan_identity_rejects_domain_owner_and_scope_staleness_exactly() {
        let proof = execution_word_proof();
        let (_runtime_owner, _domain_owner, lease) = domain();
        let mut first = RegionSetOwner::empty(&lease, geometry(1)).unwrap();
        let second = RegionSetOwner::empty(&lease, geometry(1)).unwrap();
        let identity = first.root_scan_identity(&lease).unwrap();

        assert_eq!(
            second.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::OwnerGenerationMismatch {
                owner: second.marker.generation(),
                admitted: identity.owner_generation(),
            })
        );

        first.marker.advance_scope_epoch(&lease).unwrap();
        assert_eq!(
            first.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::ScopeEpochMismatch {
                owner: first.marker.epoch(),
                admitted: identity.scope_epoch(),
            })
        );

        let (_foreign_runtime, _foreign_domain, foreign_lease) = domain();
        let foreign = RegionSetOwner::empty(&foreign_lease, geometry(1)).unwrap();
        assert_eq!(
            foreign.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::DomainMismatch)
        );
    }

    #[test]
    fn root_scan_identity_capture_keeps_the_initial_scope_epoch_lexical() {
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = RegionSetOwner::empty(&lease, geometry(1)).unwrap();
        let before = lease.lifecycle_snapshot();
        let identity = owner.root_scan_identity(&lease).unwrap();
        let after = lease.lifecycle_snapshot();

        assert_eq!(identity.scope_epoch(), owner.marker.epoch());
        assert_eq!(
            after.term_scope_epochs_issued,
            before.term_scope_epochs_issued
        );
        assert_eq!(
            after.region_owner_generations_issued,
            before.region_owner_generations_issued
        );
    }

    #[test]
    fn escaped_root_scan_identity_retains_no_domain_owner_or_backing() {
        let proof = execution_word_proof();
        let (identity, vm_probe, backing_probe) = {
            let context = AttachmentContext::new();
            let vm_probe = context._runtime_owner.weak_identity_liveness_probe();
            let (identity, backing_probe) = proof
                .with_empty_region_set_owner(&context.lease, |owner| {
                    let (candidate, backing_probe) = context.simple_candidate(owner);
                    let _attached = owner
                        .attach_unique(&context.lease, candidate)
                        .expect("the focused backing attaches to its exact owner");
                    let identity = owner
                        .root_scan_identity(&context.lease)
                        .expect("the owner and lease share one term domain");
                    assert!(backing_probe.upgrade().is_some());
                    (identity, backing_probe)
                })
                .expect("the proof callback mints one exact owner");

            assert!(identity.domain_is_live_for_test());
            assert!(identity.domain_strong_count_for_test() > 0);
            assert!(vm_probe.is_live());
            assert!(vm_probe.strong_count() > 0);
            assert!(backing_probe.upgrade().is_none());
            (identity, vm_probe, backing_probe)
        };

        assert!(!identity.domain_is_live_for_test());
        assert_eq!(identity.domain_strong_count_for_test(), 0);
        assert!(!vm_probe.is_live());
        assert_eq!(vm_probe.strong_count(), 0);
        assert!(backing_probe.upgrade().is_none());

        let (_fresh_runtime, _fresh_domain_owner, fresh_lease) = domain();
        let fresh_owner = RegionSetOwner::empty(&fresh_lease, geometry(1)).unwrap();
        assert_eq!(
            fresh_owner.shallow_validate_root_word(&identity, proof.nil()),
            Err(RegionRootValidationRejection::DomainMismatch)
        );
    }

    #[test]
    fn root_admission_requires_exact_direct_and_external_starting_loci() {
        let proof = execution_word_proof();
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = populated_owner(&lease);
        let identity = owner.root_scan_identity(&lease).unwrap();
        let direct = proof
            .direct(NonNull::from(&owner.young.words[0]), DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, direct),
            Ok(RegionRootLocus::Direct)
        );

        let interior = proof
            .direct(NonNull::from(&owner.young.words[1]), DirectKind::Boxed)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, interior),
            Err(RegionRootValidationRejection::DirectNotObjectStart)
        );
        let wrong_direct_shape = proof
            .direct(NonNull::from(&owner.young.words[0]), DirectKind::Cons)
            .unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, wrong_direct_shape),
            Err(RegionRootValidationRejection::DirectShapeMismatch)
        );

        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, _backing_probe) = context.graph_candidate(&owner);
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        let identity = owner.root_scan_identity(&context.lease).unwrap();
        let root = owner.root_id(&attached, 0).unwrap();
        let external = owner.project_root_word(&attached, &root).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, external),
            Ok(RegionRootLocus::External)
        );

        let interior = proof.external(ExternalKind::Boxed, 1, 1).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, interior),
            Err(RegionRootValidationRejection::ExternalNotObjectStart)
        );
        let wrong_external_shape = proof.external(ExternalKind::Cons, 1, 0).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, wrong_external_shape),
            Err(RegionRootValidationRejection::ExternalShapeMismatch)
        );
        let vacant = proof.external(ExternalKind::Boxed, 2, 0).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, vacant),
            Err(RegionRootValidationRejection::ExternalSlotVacant)
        );
        let missing = proof.external(ExternalKind::Boxed, 3, 0).unwrap();
        assert_eq!(
            owner.shallow_validate_root_word(&identity, missing),
            Err(RegionRootValidationRejection::ExternalSlotMissing)
        );
    }

    proptest! {
        #[test]
        fn every_minted_immediate_is_owner_neutral_and_epoch_stable(
            values in proptest::collection::vec(any::<i32>(), 0..128),
        ) {
            let proof = execution_word_proof();
            let (_runtime_owner, _domain_owner, lease) = domain();
            let owner = RegionSetOwner::empty(&lease, geometry(1)).unwrap();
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
            prop_assert_eq!(after.term_scope_epochs_issued, before.term_scope_epochs_issued);
        }
    }

    #[test]
    fn empty_owner_requests_no_backing_allocation() {
        fn assert_send<T: Send>() {}

        assert_send::<RegionSetOwner>();
        assert!(core::mem::needs_drop::<RegionSetOwner>());
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = RegionSetOwner::empty(&lease, geometry(3)).unwrap();
        let report = owner.allocation_report().unwrap();

        assert_eq!(report.owner_inline_bytes, size_of::<RegionSetOwner>());
        assert_eq!(report.young.word_count, 0);
        assert_eq!(report.old.word_count, 0);
        assert_eq!(report.cold.page_count, 0);
        assert_eq!(report.cold.slot_capacity, 0);
        assert_eq!(report.direct_requested_bytes, 0);
        assert_eq!(report.cold_requested_bytes, 0);
        assert_eq!(report.requested_bytes, 0);
        assert_eq!(report.requested_allocations, 0);
        assert_eq!(owner.cold.pages.capacity(), 0);
    }

    #[test]
    fn caller_supplied_page_geometry_remains_a_replaceable_prototype() {
        let context = AttachmentContext::new();
        let mut narrow = context.empty_owner(3);
        let mut wide = context.empty_owner(7);
        let mut attached = Vec::new();
        for _ in 0..4 {
            let (candidate, _) = context.simple_candidate(&narrow);
            attached.push(narrow.attach_unique(&context.lease, candidate).unwrap());
        }
        let (candidate, _) = context.simple_candidate(&wide);
        attached.push(wide.attach_unique(&context.lease, candidate).unwrap());
        let narrow_report = narrow.allocation_report().unwrap();
        let wide_report = wide.allocation_report().unwrap();

        assert_eq!(narrow_report.cold.page_count, 2);
        assert_eq!(narrow_report.cold.slot_capacity, 6);
        assert_eq!(narrow_report.cold.occupied_slots, 4);
        assert_eq!(
            narrow_report.cold.page_storage_requested_bytes,
            6 * size_of::<AttachmentSlotState>()
        );
        assert_eq!(wide_report.cold.page_count, 1);
        assert_eq!(wide_report.cold.slot_capacity, 7);
        assert_eq!(wide_report.cold.occupied_slots, 1);
        assert_eq!(
            wide_report.cold.page_storage_requested_bytes,
            7 * size_of::<AttachmentSlotState>()
        );
        assert!(
            narrow_report.cold.page_storage_requested_bytes
                < wide_report.cold.page_storage_requested_bytes
        );
        assert_eq!(
            narrow
                .cold
                .pages
                .iter()
                .flatten()
                .filter(|slot| matches!(slot, AttachmentSlotState::Occupied(_)))
                .count(),
            4
        );
        assert_eq!(attached.len(), 5);
    }

    #[test]
    fn guarded_append_publishes_one_complete_unique_fragment() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, backing_probe) = context.graph_candidate(&owner);
        let identity = candidate.identity();

        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        assert_eq!(attached.receipt.slot.get().get(), 1);
        assert_eq!(attached.receipt.generation.get().get(), 1);
        assert_eq!(attached.receipt.fragment_identity, identity);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 2);
        let AttachmentSlotState::Occupied(occupied) =
            owner.cold.slot(attached.receipt.slot).unwrap()
        else {
            panic!("published attachment slot must be occupied");
        };
        assert_eq!(occupied.generation, attached.receipt.generation);
        assert_eq!(occupied.next_generation.peek().unwrap().get().get(), 2);
        let RegionAttachment::Fragment(payload) = &occupied.payload;
        assert_eq!(payload.backing.identity(), identity);
        assert!(payload.backing.manifest_is_attached());
        assert!(backing_probe.upgrade().is_some());

        let report = owner.allocation_report().unwrap();
        assert_eq!(report.cold.page_count, 1);
        assert_eq!(report.cold.slot_capacity, 2);
        assert_eq!(report.cold.occupied_slots, 1);
        assert_eq!(
            report.cold.payload_requested_bytes,
            size_of::<AttachedUniquePayload>()
        );
        assert_eq!(
            report.cold.fragment_backing_requested_bytes,
            usize::try_from(payload.backing.retained_requested_bytes()).unwrap()
        );
        assert_eq!(context.fragment_domain.lifecycle_snapshot().retirements, 0);
        assert_eq!(context.manifest_domain.conservation().retired_manifests, 0);
        let term_accounting = context.lease.lifecycle_snapshot();
        assert_eq!(term_accounting.active_guards, 0);
        assert_eq!(term_accounting.guards_admitted, 1);
        assert_eq!(term_accounting.guards_released, 1);
        assert!(term_accounting.has_exact_guard_accounting());
    }

    #[test]
    fn postpublication_guard_corruption_returns_capability_and_marks_accounting_inconclusive() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, backing_probe) = context.simple_candidate(&owner);

        arm_attachment_fault(AttachmentFaultPoint::GuardAccountingCorruption);
        let returned = catch_unwind(AssertUnwindSafe(|| {
            owner.attach_unique(&context.lease, candidate)
        }));
        let attached = returned
            .expect("guard release must not unwind after publication")
            .expect("telemetry corruption must not reject completed publication");
        assert_eq!(attached.receipt.slot.get().get(), 1);
        assert_eq!(attached.receipt.generation.get().get(), 1);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 2);
        let AttachmentSlotState::Occupied(occupied) =
            owner.cold.slot(attached.receipt.slot).unwrap()
        else {
            panic!("the completed publication must remain occupied");
        };
        assert_eq!(occupied.generation, attached.receipt.generation);
        assert_eq!(occupied.next_generation.peek().unwrap().get().get(), 2);
        assert!(backing_probe.upgrade().is_some());

        let corrupted = context.lease.lifecycle_snapshot();
        assert_eq!(
            corrupted.guard_accounting_precision,
            crate::TermGuardAccountingPrecision::Inconclusive
        );
        assert!(!corrupted.has_exact_guard_accounting());

        let (second_candidate, _) = context.simple_candidate(&owner);
        let second = owner
            .attach_unique(&context.lease, second_candidate)
            .expect("sticky telemetry loss must not narrow publication authority");
        assert_eq!(second.receipt.slot.get().get(), 2);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 3);
        let after_normal_release = context.lease.lifecycle_snapshot();
        assert_eq!(
            after_normal_release.guard_accounting_precision,
            crate::TermGuardAccountingPrecision::Inconclusive
        );
        assert!(!after_normal_release.has_exact_guard_accounting());
    }

    #[test]
    fn postpublication_mutex_poison_returns_capability_and_stays_inconclusive() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, backing_probe) = context.simple_candidate(&owner);
        let before = context.lease.lifecycle_snapshot();
        assert_eq!(before.guards_admitted, 0);
        assert_eq!(before.guards_released, 0);
        assert_eq!(before.active_guards, 0);
        assert!(before.has_exact_guard_accounting());

        arm_attachment_fault(AttachmentFaultPoint::GuardAccountingPoison);
        let returned = catch_unwind(AssertUnwindSafe(|| {
            owner.attach_unique(&context.lease, candidate)
        }));
        let attached = returned
            .expect("poison recovery must not unwind after publication")
            .expect("mutex poison must not reject completed publication");
        assert_eq!(attached.receipt.slot.get().get(), 1);
        assert_eq!(attached.receipt.generation.get().get(), 1);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 2);
        let AttachmentSlotState::Occupied(occupied) =
            owner.cold.slot(attached.receipt.slot).unwrap()
        else {
            panic!("the completed publication must remain occupied");
        };
        assert_eq!(occupied.generation, attached.receipt.generation);
        assert_eq!(occupied.next_generation.peek().unwrap().get().get(), 2);
        assert!(backing_probe.upgrade().is_some());

        let poisoned = context.lease.lifecycle_snapshot();
        assert_eq!(poisoned.active_guards, 0);
        assert_eq!(poisoned.guards_admitted, 1);
        assert_eq!(poisoned.guards_released, 1);
        assert_eq!(
            poisoned.guard_accounting_precision,
            crate::TermGuardAccountingPrecision::Inconclusive
        );
        assert!(!poisoned.has_exact_guard_accounting());
        assert!(
            !context
                .lease
                .lifecycle_snapshot()
                .has_exact_guard_accounting()
        );

        let (second_candidate, _) = context.simple_candidate(&owner);
        let second = owner
            .attach_unique(&context.lease, second_candidate)
            .expect("sticky poison observation must not narrow publication authority");
        assert_eq!(second.receipt.slot.get().get(), 2);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 3);
        let after_normal_release = context.lease.lifecycle_snapshot();
        assert_eq!(after_normal_release.active_guards, 0);
        assert_eq!(after_normal_release.guards_admitted, 2);
        assert_eq!(after_normal_release.guards_released, 2);
        assert_eq!(
            after_normal_release.guard_accounting_precision,
            crate::TermGuardAccountingPrecision::Inconclusive
        );
        assert!(!after_normal_release.has_exact_guard_accounting());
    }

    #[test]
    fn append_cursor_and_generation_commit_only_after_publication() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let initial_target = owner.claim(&context.lease).unwrap();
        let mut model = AttachmentReferenceModel::default();

        for point in [
            AttachmentFaultPoint::PageAllocation,
            AttachmentFaultPoint::PayloadAllocation,
            AttachmentFaultPoint::Publication,
        ] {
            let before_slot = owner.cold.next_slot;
            let (candidate, probe) = context.simple_candidate(&owner);
            model.admit_candidate();
            arm_attachment_fault(point);
            assert!(matches!(
                owner.attach_unique(&context.lease, candidate),
                Err(UniqueAttachmentRejection::Directory(
                    AttachmentDirectoryRejection::InjectedFailure
                ))
            ));
            assert_eq!(owner.cold.next_slot, before_slot);
            assert_eq!(owner.cold.pages.len(), 0);
            assert_eq!(
                owner.claim(&context.lease).unwrap().generation(),
                initial_target.generation()
            );
            assert_eq!(
                owner.claim(&context.lease).unwrap().epoch(),
                initial_target.epoch()
            );
            assert!(probe.upgrade().is_none());
            model.retire_unpublished();
        }
        assert_eq!(context.fragment_domain.lifecycle_snapshot().retirements, 3);
        assert_eq!(context.manifest_domain.conservation().retired_manifests, 3);
        model.assert_matches(context.fragment_domain.lifecycle_snapshot());

        let (candidate, probe) = context.simple_candidate(&owner);
        model.admit_candidate();
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        model.publish();
        assert_eq!(attached.receipt.slot.get().get(), 1);
        assert_eq!(attached.receipt.generation.get().get(), 1);
        assert!(probe.upgrade().is_some());
        model.assert_matches(context.fragment_domain.lifecycle_snapshot());

        drop(owner);
        model.owner_teardown();
        model.assert_matches(context.fragment_domain.lifecycle_snapshot());
        drop(attached);
        model.assert_matches(context.fragment_domain.lifecycle_snapshot());
    }

    #[test]
    fn stale_wrong_foreign_and_closing_targets_consume_candidates_once() {
        let stale = AttachmentContext::new();
        let mut stale_owner = stale.empty_owner(2);
        let (candidate, stale_probe) = stale.simple_candidate(&stale_owner);
        stale_owner
            .marker
            .advance_scope_epoch(&stale.lease)
            .unwrap();
        assert!(matches!(
            stale_owner.attach_unique(&stale.lease, candidate),
            Err(UniqueAttachmentRejection::Guard(
                TermPublicationGuardRejection::ScopeEpochMismatch
            ))
        ));
        assert_eq!(stale_owner.cold.next_slot.peek().unwrap().get().get(), 1);
        assert!(stale_probe.upgrade().is_none());

        let wrong = AttachmentContext::new();
        let owner_a = wrong.empty_owner(2);
        let mut owner_b = wrong.empty_owner(2);
        let (candidate, wrong_probe) = wrong.simple_candidate(&owner_a);
        assert!(matches!(
            owner_b.attach_unique(&wrong.lease, candidate),
            Err(UniqueAttachmentRejection::Guard(
                TermPublicationGuardRejection::OwnerGenerationMismatch
            ))
        ));
        assert_eq!(owner_b.cold.next_slot.peek().unwrap().get().get(), 1);
        assert!(wrong_probe.upgrade().is_none());

        let foreign = AttachmentContext::new();
        let other = AttachmentContext::new();
        let mut foreign_owner = foreign.empty_owner(2);
        let (candidate, foreign_probe) = foreign.simple_candidate(&foreign_owner);
        assert!(matches!(
            foreign_owner.attach_unique(&other.lease, candidate),
            Err(UniqueAttachmentRejection::Target(
                TermDomainClockRejection::DomainMismatch
            ))
        ));
        assert_eq!(foreign_owner.cold.next_slot.peek().unwrap().get().get(), 1);
        assert!(foreign_probe.upgrade().is_none());

        let closing = AttachmentContext::new();
        let mut closing_owner = closing.empty_owner(2);
        let (candidate, closing_probe) = closing.simple_candidate(&closing_owner);
        closing.term_owner.begin_close();
        assert!(matches!(
            closing_owner.attach_unique(&closing.lease, candidate),
            Err(UniqueAttachmentRejection::Guard(
                TermPublicationGuardRejection::Closing
            ))
        ));
        assert_eq!(closing_owner.cold.next_slot.peek().unwrap().get().get(), 1);
        assert!(closing_probe.upgrade().is_none());

        assert_eq!(stale.fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(wrong.fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(foreign.fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(closing.fragment_domain.lifecycle_snapshot().retirements, 1);
    }

    #[test]
    fn append_is_sequential_across_pages_and_preserves_next_generations() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let mut attached = Vec::new();
        for expected_slot in 1..=5 {
            let (candidate, _) = context.simple_candidate(&owner);
            let capability = owner.attach_unique(&context.lease, candidate).unwrap();
            assert_eq!(capability.receipt.slot.get().get(), expected_slot);
            assert_eq!(capability.receipt.generation.get().get(), 1);
            attached.push(capability);
        }
        assert_eq!(owner.cold.pages.len(), 3);
        assert_eq!(owner.cold.next_slot.peek().unwrap().get().get(), 6);
        for capability in &attached {
            let AttachmentSlotState::Occupied(slot) =
                owner.cold.slot(capability.receipt.slot).unwrap()
            else {
                panic!("every issued slot remains occupied");
            };
            assert_eq!(slot.next_generation.peek().unwrap().get().get(), 2);
        }
        assert!(matches!(
            owner.cold.pages[2][1],
            AttachmentSlotState::Vacant(_)
        ));
    }

    #[test]
    fn append_exhaustion_never_wraps_slot_or_generation_authority() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let mut page = owner.cold.allocate_vacant_page().unwrap();
        page[0] = AttachmentSlotState::Vacant(VacantAttachmentSlot {
            next_generation: AttachmentGenerationCursor::starting_at(
                NonZeroU64::new(u64::MAX).unwrap(),
            ),
        });
        owner.cold.pages.push(page);
        let (candidate, _) = context.simple_candidate(&owner);
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        assert_eq!(attached.receipt.generation.get().get(), u64::MAX);
        let AttachmentSlotState::Occupied(slot) = owner.cold.slot(attached.receipt.slot).unwrap()
        else {
            panic!("the maximum generation publishes normally");
        };
        assert_eq!(slot.next_generation, AttachmentGenerationCursor::Exhausted);

        owner.cold.next_slot = AttachmentSlotCursor::Exhausted;
        let (candidate, probe) = context.simple_candidate(&owner);
        assert!(matches!(
            owner.attach_unique(&context.lease, candidate),
            Err(UniqueAttachmentRejection::Directory(
                AttachmentDirectoryRejection::SlotExhausted
            ))
        ));
        assert_eq!(owner.cold.next_slot, AttachmentSlotCursor::Exhausted);
        assert!(probe.upgrade().is_none());
    }

    #[test]
    fn root_projection_and_field_scan_preserve_order_locality_and_sharing() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, _) = context.graph_candidate(&owner);
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        let before_owner = owner.allocation_report().unwrap();
        let before_fragment = context.fragment_domain.lifecycle_snapshot();
        let before_manifest = context.manifest_domain.conservation();

        let outer_root = owner.root_id(&attached, 0).unwrap();
        let cons_root = owner.root_id(&attached, 1).unwrap();
        let outer_word = owner.project_root_word(&attached, &outer_root).unwrap();
        let cons_word = owner.project_root_word(&attached, &cons_root).unwrap();
        let outer = owner.project_attached(&attached, outer_word).unwrap();
        let cons_root_projection = owner.project_attached(&attached, cons_word).unwrap();
        assert_eq!(outer.resolved.packed_coordinate(), 0);
        assert_eq!(outer.resolved.shape(), FragmentObjectShape::Tuple);
        assert_eq!(cons_root_projection.resolved.packed_coordinate(), 1 << 24);
        assert_eq!(
            cons_root_projection.resolved.shape(),
            FragmentObjectShape::Cons
        );

        let mut outer_fields = outer.scan_fields();
        assert!(matches!(
            outer_fields.next().unwrap().unwrap(),
            AttachedField::Small(11)
        ));
        assert!(matches!(
            outer_fields.next().unwrap().unwrap(),
            AttachedField::Atom(7)
        ));
        let AttachedField::Local(cons_from_outer) = outer_fields.next().unwrap().unwrap() else {
            panic!("the third tuple field is the cross-segment cons");
        };
        let AttachedField::Local(inner_from_outer) = outer_fields.next().unwrap().unwrap() else {
            panic!("the fourth tuple field is the shared inner tuple");
        };
        assert!(outer_fields.next().is_none());
        assert_eq!(cons_from_outer.resolved, cons_root_projection.resolved);

        let mut cons_fields = cons_from_outer.scan_fields();
        assert!(matches!(
            cons_fields.next().unwrap().unwrap(),
            AttachedField::Nil
        ));
        let AttachedField::Local(inner_from_cons) = cons_fields.next().unwrap().unwrap() else {
            panic!("the cons tail shares the inner tuple");
        };
        assert!(cons_fields.next().is_none());
        assert_eq!(inner_from_outer.resolved, inner_from_cons.resolved);
        let mut inner_fields = inner_from_cons.scan_fields();
        assert!(matches!(
            inner_fields.next().unwrap().unwrap(),
            AttachedField::Nil
        ));
        assert!(inner_fields.next().is_none());

        assert_eq!(owner.allocation_report().unwrap(), before_owner);
        assert_eq!(
            context.fragment_domain.lifecycle_snapshot(),
            before_fragment
        );
        assert_eq!(context.manifest_domain.conservation(), before_manifest);
    }

    #[test]
    fn projection_rejects_every_receipt_generation_identity_and_locus_mismatch() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, _) = context.graph_candidate(&owner);
        let mut attached = owner.attach_unique(&context.lease, candidate).unwrap();
        let root = owner.root_id(&attached, 0).unwrap();
        let word = owner.project_root_word(&attached, &root).unwrap();
        let correct_target = owner.claim(&context.lease).unwrap().nonowning_receipt();
        let correct_slot = attached.receipt.slot;
        let correct_generation = attached.receipt.generation;
        let correct_identity = attached.receipt.fragment_identity;

        let other_owner = context.empty_owner(2);
        attached.receipt.target = other_owner
            .claim(&context.lease)
            .unwrap()
            .nonowning_receipt();
        assert!(matches!(
            owner.project_attached(&attached, word),
            Err(AttachedProjectionRejection::WrongTargetReceipt)
        ));
        attached.receipt.target = correct_target;

        attached.receipt.slot = AttachmentSlot(NonZeroU32::new(2).unwrap());
        assert!(matches!(
            owner.project_attached(&attached, word),
            Err(AttachedProjectionRejection::VacantSlot)
        ));
        attached.receipt.slot = AttachmentSlot(NonZeroU32::new(3).unwrap());
        assert!(matches!(
            owner.project_attached(&attached, word),
            Err(AttachedProjectionRejection::MissingSlot)
        ));
        attached.receipt.slot = correct_slot;

        attached.receipt.generation = AttachmentGeneration(NonZeroU64::new(2).unwrap());
        assert!(matches!(
            owner.project_attached(&attached, word),
            Err(AttachedProjectionRejection::AttachmentGenerationMismatch)
        ));
        attached.receipt.generation = correct_generation;

        let (other_candidate, _) = context.simple_candidate(&owner);
        attached.receipt.fragment_identity = other_candidate.identity();
        other_candidate.retire();
        assert!(matches!(
            owner.project_attached(&attached, word),
            Err(AttachedProjectionRejection::FragmentIdentityMismatch)
        ));
        attached.receipt.fragment_identity = correct_identity;

        assert!(matches!(
            owner.project_attached(&attached, ExecutionWord::nil()),
            Err(AttachedProjectionRejection::NotExternal)
        ));
        let wrong_slot = ExecutionWord::external(ExternalKind::Boxed, 2, 0).unwrap();
        assert!(matches!(
            owner.project_attached(&attached, wrong_slot),
            Err(AttachedProjectionRejection::WrongWordSlot)
        ));
        let outside = ExecutionWord::external(ExternalKind::Boxed, 1, 2 << 24).unwrap();
        assert!(matches!(
            owner.project_attached(&attached, outside),
            Err(AttachedProjectionRejection::Compact(
                CompactTupleConsProjectionRejection::CoordinateOutsideBacking
            ))
        ));
        let interior = ExecutionWord::external(ExternalKind::Boxed, 1, 1).unwrap();
        assert!(matches!(
            owner.project_attached(&attached, interior),
            Err(AttachedProjectionRejection::Compact(
                CompactTupleConsProjectionRejection::NotObjectStart
            ))
        ));
        let wrong_shape = ExecutionWord::external(ExternalKind::Cons, 1, 0).unwrap();
        assert!(matches!(
            owner.project_attached(&attached, wrong_shape),
            Err(AttachedProjectionRejection::Compact(
                CompactTupleConsProjectionRejection::ShapeMismatch
            ))
        ));

        let (second_candidate, _) = context.simple_candidate(&owner);
        let second = owner
            .attach_unique(&context.lease, second_candidate)
            .unwrap();
        let foreign_root = owner.root_id(&second, 0).unwrap();
        assert!(matches!(
            owner.project_root_word(&attached, &foreign_root),
            Err(AttachedProjectionRejection::Root(
                RootResolutionRejection::GenerationMismatch
            ))
        ));
    }

    #[test]
    fn immediate_scanner_supports_deep_iterative_caller_traversal() {
        const DEPTH: usize = 10_000;

        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let mut words = Vec::with_capacity(DEPTH * 2);
        let mut starts = Vec::with_capacity(DEPTH);
        for index in 0..DEPTH {
            let raw_offset = u64::try_from(index * 2).unwrap();
            let offset = WordOffset::new(raw_offset).unwrap();
            words.push(proof.fragment_header(ObjectKind::Tuple, 1).unwrap());
            words.push(if index + 1 == DEPTH {
                proof.fragment_nil()
            } else {
                proof.fragment_local(
                    FragmentReferenceKind::Boxed,
                    segment,
                    WordOffset::new(raw_offset + 2).unwrap(),
                )
            });
            starts.push(proof.fragment_object_start(offset, FragmentObjectShape::Tuple));
        }
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(
            FragmentRootShape::Boxed,
            segment,
            WordOffset::new(0).unwrap(),
        );
        let (candidate, _) = context.candidate(&owner, vec![structural], vec![root]);
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        let root = owner.root_id(&attached, 0).unwrap();
        let word = owner.project_root_word(&attached, &root).unwrap();
        let mut projection = owner.project_attached(&attached, word).unwrap();

        for level in 0..DEPTH {
            let field = {
                let mut fields = projection.scan_fields();
                let field = fields.next().unwrap().unwrap();
                assert!(fields.next().is_none());
                field
            };
            if level + 1 == DEPTH {
                assert!(matches!(field, AttachedField::Nil));
            } else {
                let AttachedField::Local(next) = field else {
                    panic!("every nonterminal tuple points to the next tuple");
                };
                projection = next;
            }
        }
    }

    #[test]
    fn owner_teardown_retires_backing_while_nonowning_capability_survives() {
        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let (candidate, probe) = context.simple_candidate(&owner);
        let attached = owner.attach_unique(&context.lease, candidate).unwrap();
        assert!(probe.upgrade().is_some());
        assert_eq!(context.fragment_domain.lifecycle_snapshot().retirements, 0);

        drop(owner);
        assert!(probe.upgrade().is_none());
        let retired = context.fragment_domain.lifecycle_snapshot();
        assert_eq!(retired.retirements, 1);
        assert_eq!(retired.live_backing_requested_bytes, 0);
        assert_eq!(retired.live_backing_requested_allocations, 0);
        assert_eq!(context.manifest_domain.conservation().retired_manifests, 1);
        drop(attached);
        assert_eq!(context.fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(context.manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn region_set_placement_bounds_independently_reject_each_allocation_limit() {
        let passing = RegionSetPlacementCandidateReport {
            candidate: RegionSetPlacementCandidate::BoxedSemanticPrototype,
            inline_handle_bytes: 8,
            empty_placement_requested_bytes: 40,
            empty_direct_backing_requested_bytes: 0,
            empty_cold_backing_requested_bytes: 0,
            empty_placement_allocations: 1,
            inhabited_placement_allocations: 1,
            direct_indirection_depth: 2,
            cold_slot_indirection_depth: 3,
            cold_payload_indirection_depth: 4,
            direct_path_arc_operations: 0,
            semantic_status: RegionSetPlacementSemanticStatus::CompleteSelectionContract,
        };
        assert!(passing.satisfies_numeric_slice_5b_bounds());
        assert!(passing.satisfies_slice_5b_bounds());

        let excess_empty_allocations = RegionSetPlacementCandidateReport {
            empty_placement_allocations: 2,
            ..passing
        };
        assert_eq!(excess_empty_allocations.inhabited_placement_allocations, 1);
        assert!(!excess_empty_allocations.satisfies_slice_5b_bounds());

        let excess_inhabited_allocations = RegionSetPlacementCandidateReport {
            inhabited_placement_allocations: 2,
            ..passing
        };
        assert_eq!(excess_inhabited_allocations.empty_placement_allocations, 1);
        assert!(!excess_inhabited_allocations.satisfies_slice_5b_bounds());
    }

    #[test]
    fn region_set_placement_candidates_expose_the_exact_remaining_tradeoff() {
        let (_runtime_owner, _term_owner, lease) = domain();
        let boxed = BoxedSemanticRegionSetPlacement {
            owner: Box::new(RegionSetOwner::empty(&lease, geometry(2)).unwrap()),
        };
        let boxed_backing = boxed.owner.allocation_report().unwrap();
        assert_eq!(boxed_backing.direct_requested_bytes, 0);
        assert_eq!(boxed_backing.cold_requested_bytes, 0);
        assert_eq!(boxed_backing.requested_allocations, 0);

        let lazy = LazySplitRegionSetPlacement {
            core: Box::new(LazySplitRegionSetPlacementCore {
                marker: lease.mint_publication_target_marker().unwrap(),
                storage: None,
            }),
        };
        assert!(lazy.core.storage.is_none());

        assert_eq!(size_of::<BoxedSemanticRegionSetPlacement>(), 8);
        assert_eq!(size_of::<LazySplitRegionSetPlacement>(), 8);
        assert_eq!(size_of::<LazySplitRegionSetPlacementCore>(), 32);
        assert_eq!(size_of::<LazySplitRegionSetStorage>(), 104);

        let [
            boxed_report,
            lazy_report,
            compact_boxed_report,
            fixed_report,
        ] = execution_word_proof().region_set_placement_candidate_reports();
        assert_eq!(
            boxed_report.candidate,
            RegionSetPlacementCandidate::BoxedSemanticPrototype
        );
        assert_eq!(boxed_report.inline_handle_bytes, 8);
        assert_eq!(boxed_report.empty_placement_requested_bytes, 128);
        assert_eq!(boxed_report.empty_direct_backing_requested_bytes, 0);
        assert_eq!(boxed_report.empty_cold_backing_requested_bytes, 0);
        assert_eq!(boxed_report.empty_placement_allocations, 1);
        assert_eq!(boxed_report.inhabited_placement_allocations, 1);
        assert_eq!(boxed_report.direct_indirection_depth, 2);
        assert_eq!(boxed_report.cold_slot_indirection_depth, 3);
        assert_eq!(boxed_report.cold_payload_indirection_depth, 4);
        assert_eq!(boxed_report.direct_path_arc_operations, 0);
        assert_eq!(
            boxed_report.semantic_status,
            RegionSetPlacementSemanticStatus::RetainsSemanticPrototypeOnly
        );
        assert_eq!(boxed_report.empty_owner_requested_bytes(), Some(136));
        assert_eq!(
            boxed_report.empty_owner_requested_bytes_for(10_000),
            Some(1_360_000)
        );
        assert_eq!(
            boxed_report.empty_owner_requested_bytes_for(100_000),
            Some(13_600_000)
        );
        assert!(!boxed_report.satisfies_slice_5b_bounds());

        assert_eq!(
            lazy_report.candidate,
            RegionSetPlacementCandidate::LazySplitSemanticPrototype
        );
        assert_eq!(lazy_report.inline_handle_bytes, 8);
        assert_eq!(lazy_report.empty_placement_requested_bytes, 32);
        assert_eq!(lazy_report.empty_direct_backing_requested_bytes, 0);
        assert_eq!(lazy_report.empty_cold_backing_requested_bytes, 0);
        assert_eq!(lazy_report.empty_placement_allocations, 1);
        assert_eq!(lazy_report.inhabited_placement_allocations, 2);
        assert_eq!(lazy_report.direct_indirection_depth, 3);
        assert_eq!(lazy_report.cold_slot_indirection_depth, 4);
        assert_eq!(lazy_report.cold_payload_indirection_depth, 5);
        assert_eq!(lazy_report.direct_path_arc_operations, 0);
        assert_eq!(
            lazy_report.semantic_status,
            RegionSetPlacementSemanticStatus::RetainsSemanticPrototypeOnly
        );
        assert_eq!(lazy_report.empty_owner_requested_bytes(), Some(40));
        assert_eq!(
            lazy_report.empty_owner_requested_bytes_for(10_000),
            Some(400_000)
        );
        assert_eq!(
            lazy_report.empty_owner_requested_bytes_for(100_000),
            Some(4_000_000)
        );
        assert!(!lazy_report.satisfies_slice_5b_bounds());

        assert_eq!(size_of::<CompactPublicationTargetMarkerLayout>(), 16);
        assert_eq!(size_of::<CompactBoxedComponentsPlacement>(), 8);
        assert_eq!(size_of::<CompactBoxedComponentsCore>(), 40);
        assert_eq!(
            compact_boxed_report.candidate,
            RegionSetPlacementCandidate::CompactBoxedComponents
        );
        assert_eq!(compact_boxed_report.inline_handle_bytes, 8);
        assert_eq!(compact_boxed_report.empty_placement_requested_bytes, 40);
        assert_eq!(compact_boxed_report.empty_direct_backing_requested_bytes, 0);
        assert_eq!(compact_boxed_report.empty_cold_backing_requested_bytes, 0);
        assert_eq!(compact_boxed_report.empty_placement_allocations, 1);
        assert_eq!(compact_boxed_report.inhabited_placement_allocations, 4);
        assert_eq!(compact_boxed_report.direct_indirection_depth, 3);
        assert_eq!(compact_boxed_report.cold_slot_indirection_depth, 4);
        assert_eq!(compact_boxed_report.cold_payload_indirection_depth, 5);
        assert_eq!(compact_boxed_report.direct_path_arc_operations, 0);
        assert_eq!(
            compact_boxed_report.semantic_status,
            RegionSetPlacementSemanticStatus::CompactDomainScopeUnproven
        );
        assert_eq!(compact_boxed_report.empty_owner_requested_bytes(), Some(48));
        assert_eq!(
            compact_boxed_report.empty_owner_requested_bytes_for(10_000),
            Some(480_000)
        );
        assert_eq!(
            compact_boxed_report.empty_owner_requested_bytes_for(100_000),
            Some(4_800_000)
        );
        assert!(!compact_boxed_report.satisfies_slice_5b_bounds());

        assert_eq!(size_of::<CompactFixedBackingPlacement>(), 8);
        assert_eq!(size_of::<CompactFixedBackingCore>(), 40);
        assert_eq!(size_of::<FixedDirectBacking>(), 576);
        assert_eq!(size_of::<FixedColdBacking>(), 1_536);
        assert_eq!(
            fixed_report.candidate,
            RegionSetPlacementCandidate::CompactFixedBacking
        );
        assert_eq!(fixed_report.inline_handle_bytes, 8);
        assert_eq!(fixed_report.empty_placement_requested_bytes, 40);
        assert_eq!(fixed_report.empty_direct_backing_requested_bytes, 0);
        assert_eq!(fixed_report.empty_cold_backing_requested_bytes, 0);
        assert_eq!(fixed_report.empty_placement_allocations, 1);
        assert_eq!(fixed_report.inhabited_placement_allocations, 1);
        assert_eq!(fixed_report.direct_indirection_depth, 2);
        assert_eq!(fixed_report.cold_slot_indirection_depth, 2);
        assert_eq!(fixed_report.cold_payload_indirection_depth, 3);
        assert_eq!(fixed_report.direct_path_arc_operations, 0);
        assert_eq!(
            fixed_report.semantic_status,
            RegionSetPlacementSemanticStatus::CompactDomainScopeAndScalableGrowthUnproven
        );
        assert_eq!(fixed_report.empty_owner_requested_bytes(), Some(48));
        assert_eq!(
            fixed_report.empty_owner_requested_bytes_for(10_000),
            Some(480_000)
        );
        assert_eq!(
            fixed_report.empty_owner_requested_bytes_for(100_000),
            Some(4_800_000)
        );
        assert!(fixed_report.satisfies_numeric_slice_5b_bounds());
        assert!(!fixed_report.satisfies_slice_5b_bounds());
    }

    #[test]
    fn inhabited_layout_and_density_ledgers_remain_disjoint_and_checked() {
        fn checked_density(processes: usize) -> Option<(usize, usize)> {
            Some((
                processes.checked_mul(size_of::<RegionSetOwner>())?,
                processes.checked_mul(0)?,
            ))
        }

        assert_eq!(align_of::<RegionSetOwner>(), 8);
        assert_eq!(align_of::<AttachmentSlotState>(), 8);
        assert_eq!(align_of::<AttachedUniquePayload>(), 8);
        assert_eq!(align_of::<AttachedUnique>(), 8);
        assert_eq!(align_of::<AttachedProjection<'static>>(), 8);
        assert_eq!(size_of::<RegionSetOwner>(), 128);
        assert_eq!(size_of::<ColdAttachmentDirectory>(), 40);
        assert_eq!(size_of::<AttachmentSlotState>(), 24);
        assert_eq!(size_of::<VacantAttachmentSlot>(), 8);
        assert_eq!(size_of::<OccupiedAttachmentSlot>(), 24);
        assert_eq!(size_of::<RegionAttachment>(), 8);
        assert_eq!(size_of::<AttachedUniquePayload>(), 128);
        assert_eq!(size_of::<SealedFragmentBacking>(), 128);
        assert_eq!(size_of::<crate::TupleConsFragmentManifest>(), 48);
        assert_eq!(size_of::<AttachedPublicationReceipt>(), 56);
        assert_eq!(size_of::<AttachedUnique>(), 56);
        assert_eq!(size_of::<AttachedProjection<'static>>(), 40);
        assert_eq!(
            checked_density(10_000),
            Some((10_000 * size_of::<RegionSetOwner>(), 0))
        );
        assert_eq!(
            checked_density(100_000),
            Some((100_000 * size_of::<RegionSetOwner>(), 0))
        );

        let context = AttachmentContext::new();
        let mut owner = context.empty_owner(2);
        let empty = owner.allocation_report().unwrap();
        assert_eq!(empty.requested_bytes, 0);
        assert_eq!(empty.requested_allocations, 0);
        let (candidate, _) = context.simple_candidate(&owner);
        let _attached = owner.attach_unique(&context.lease, candidate).unwrap();
        let inhabited = owner.allocation_report().unwrap();
        assert_eq!(inhabited.cold.directory_requested_bytes, 16);
        assert_eq!(inhabited.cold.page_storage_requested_bytes, 48);
        assert_eq!(inhabited.cold.payload_requested_bytes, 128);
        assert_eq!(inhabited.cold.fragment_backing_requested_bytes, 73);
        assert_eq!(inhabited.cold_requested_bytes, 265);
        assert_eq!(inhabited.cold.directory_allocations, 1);
        assert_eq!(inhabited.cold.page_allocations, 1);
        assert_eq!(inhabited.cold.payload_allocations, 1);
        assert_eq!(inhabited.cold.fragment_backing_requested_allocations, 4);
        assert_eq!(inhabited.requested_allocations, 7);
        println!(
            "resident-mailbox-attachment-ledger-v1 directory={} page={} payload={} \
             manifest_inline={} fragment_backing={} total={} allocations={} \
             manifest_is_embedded=true backing_is_separate=true",
            inhabited.cold.directory_requested_bytes,
            inhabited.cold.page_storage_requested_bytes,
            inhabited.cold.payload_requested_bytes,
            size_of::<crate::TupleConsFragmentManifest>(),
            inhabited.cold.fragment_backing_requested_bytes,
            inhabited.cold_requested_bytes,
            inhabited.requested_allocations,
        );
        assert_eq!(
            inhabited.cold_requested_bytes,
            inhabited.cold.directory_requested_bytes
                + inhabited.cold.page_storage_requested_bytes
                + inhabited.cold.payload_requested_bytes
                + inhabited.cold.fragment_backing_requested_bytes
        );
        assert_eq!(
            inhabited.requested_bytes,
            inhabited.direct_requested_bytes + inhabited.cold_requested_bytes
        );
        assert_eq!(
            inhabited.requested_allocations,
            inhabited.cold.directory_allocations
                + inhabited.cold.page_allocations
                + inhabited.cold.payload_allocations
                + inhabited.cold.fragment_backing_requested_allocations
        );

        let lifecycle = context.fragment_domain.lifecycle_snapshot();
        assert_eq!(
            u64::try_from(inhabited.cold.fragment_backing_requested_bytes).unwrap(),
            lifecycle.live_backing_requested_bytes
        );
        assert_eq!(
            u64::try_from(inhabited.cold.fragment_backing_requested_allocations).unwrap(),
            lifecycle.live_backing_requested_allocations
        );
        let non_fragment_requested_bytes = inhabited.cold.directory_requested_bytes
            + inhabited.cold.page_storage_requested_bytes
            + inhabited.cold.payload_requested_bytes;
        assert_eq!(
            inhabited.cold_requested_bytes,
            non_fragment_requested_bytes
                + usize::try_from(lifecycle.live_backing_requested_bytes).unwrap(),
            "the lifecycle snapshot equals, rather than augments, the physical Fragment row"
        );
        let non_fragment_allocations = inhabited.cold.directory_allocations
            + inhabited.cold.page_allocations
            + inhabited.cold.payload_allocations;
        assert_eq!(
            inhabited.requested_allocations,
            non_fragment_allocations
                + usize::try_from(lifecycle.live_backing_requested_allocations).unwrap(),
            "the lifecycle snapshot equals, rather than augments, the physical Fragment row"
        );
    }

    #[test]
    fn direct_spaces_validate_bounds_exact_starts_and_shapes_in_constant_time() {
        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = populated_owner(&lease);
        let proof = execution_word_proof();
        let before = owner.allocation_report().unwrap();

        assert_eq!(before.young.word_count, 3);
        assert_eq!(before.young.indexed_word_count, 3);
        assert_eq!(before.old.word_count, 2);
        assert_eq!(before.old.indexed_word_count, 2);
        assert_eq!(
            before.direct_requested_bytes,
            5 * size_of::<ObjectStorageWord>() + 5 * size_of::<DirectStartShape>()
        );
        assert_eq!(before.requested_allocations, 4);
        assert_eq!(before.cold_requested_bytes, 0);

        let young_boxed = direct_reference(&proof, &owner.young, 0, DirectKind::Boxed);
        assert_eq!(
            owner.validate_direct(young_boxed),
            Ok(DirectObjectLocus {
                space: ProcessSpaceKind::Young,
                word_index: 0,
                kind: DirectKind::Boxed,
            })
        );
        let old_cons = direct_reference(&proof, &owner.old, 0, DirectKind::Cons);
        assert_eq!(
            owner.validate_direct(old_cons),
            Ok(DirectObjectLocus {
                space: ProcessSpaceKind::Old,
                word_index: 0,
                kind: DirectKind::Cons,
            })
        );

        let interior = direct_reference(&proof, &owner.young, 1, DirectKind::Boxed);
        assert_eq!(
            owner.validate_direct(interior),
            Err(DirectProjectionRejection::NotObjectStart {
                space: ProcessSpaceKind::Young,
                word_index: 1,
            })
        );
        let wrong_shape = direct_reference(&proof, &owner.young, 0, DirectKind::Cons);
        assert_eq!(
            owner.validate_direct(wrong_shape),
            Err(DirectProjectionRejection::ShapeMismatch {
                space: ProcessSpaceKind::Young,
                word_index: 0,
                indexed: DirectKind::Boxed,
                encoded: DirectKind::Cons,
            })
        );
        let outside_word = 0_u64;
        let outside = proof
            .direct(NonNull::from(&outside_word), DirectKind::Boxed)
            .unwrap();
        let DecodedExecutionWord::Direct(outside) = proof.classify(outside).unwrap() else {
            unreachable!("the proof minted a direct word")
        };
        assert_eq!(
            owner.validate_direct(outside),
            Err(DirectProjectionRejection::OutsideDirectSpaces)
        );

        assert_eq!(owner.allocation_report().unwrap(), before);
        assert_eq!(owner.cold.pages.len(), 0);
    }

    #[test]
    fn direct_space_builder_rejects_invalid_start_metadata() {
        let proof = execution_word_proof();
        let length_mismatch = DirectProcessSpacePrototype::new(vec![proof.free()], vec![])
            .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            length_mismatch.err(),
            Some(DirectProcessSpaceRejection::IndexLengthMismatch {
                word_count: 1,
                index_count: 0,
            })
        );

        let missing_header = DirectProcessSpacePrototype::new(
            vec![proof.execution_storage(proof.nil())],
            vec![DirectStartShape::Boxed],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            missing_header.err(),
            Some(DirectProcessSpaceRejection::BoxedStartWithoutHeader { word_index: 0 })
        );

        let short_cons = DirectProcessSpacePrototype::new(
            vec![proof.execution_storage(proof.nil())],
            vec![DirectStartShape::Cons],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            short_cons.err(),
            Some(DirectProcessSpaceRejection::ObjectOutsideSpace { word_index: 0 })
        );

        let overlap = DirectProcessSpacePrototype::new(
            vec![
                proof.object_header(ObjectKind::Tuple, 1).unwrap(),
                proof.object_header(ObjectKind::Tuple, 0).unwrap(),
            ],
            vec![DirectStartShape::Boxed, DirectStartShape::Boxed],
        )
        .build(DirectStartIndexPrototype::DenseBytePerWord);
        assert_eq!(
            overlap.err(),
            Some(DirectProcessSpaceRejection::OverlappingObjectStart {
                word_index: 1,
                occupied_until: 2,
            })
        );
    }

    #[test]
    fn attachment_slot_and_generation_cursors_exhaust_without_wrapping() {
        let last_slot = NonZeroU32::new(MAX_EXECUTION_EXTERNAL_OWNER_SLOT).unwrap();
        let mut slots = AttachmentSlotCursor::starting_at(last_slot);
        assert_eq!(slots.issue().unwrap().get(), last_slot);
        assert_eq!(slots.issue(), None);
        assert_eq!(slots, AttachmentSlotCursor::Exhausted);

        let last_generation = NonZeroU64::new(u64::MAX).unwrap();
        let mut generations = AttachmentGenerationCursor::starting_at(last_generation);
        assert_eq!(generations.issue().unwrap().get(), last_generation);
        assert_eq!(generations.issue(), None);
        assert_eq!(generations, AttachmentGenerationCursor::Exhausted);
    }

    #[test]
    fn owner_moves_and_drops_as_one_storage_lifetime() {
        fn move_once(owner: RegionSetOwner) -> RegionSetOwner {
            owner
        }

        let (_runtime_owner, _domain_owner, lease) = domain();
        let owner = populated_owner(&lease);
        let first_generation = owner.claim(&lease).unwrap().generation();
        let report = owner.allocation_report().unwrap();
        let owner = move_once(owner);
        assert_eq!(owner.allocation_report().unwrap(), report);
        drop(owner);

        let replacement = RegionSetOwner::empty(&lease, geometry(5)).unwrap();
        assert_ne!(
            replacement.claim(&lease).unwrap().generation(),
            first_generation
        );
    }

    #[test]
    fn term_domains_and_direct_spaces_do_not_cross_authority() {
        let (_runtime_a, _owner_a, lease_a) = domain();
        let (_runtime_b, _owner_b, lease_b) = domain();
        let region_a = populated_owner(&lease_a);
        let region_b = populated_owner(&lease_b);
        let proof = execution_word_proof();

        assert_eq!(
            region_a.claim(&lease_b).err(),
            Some(TermDomainClockRejection::DomainMismatch)
        );
        let reference_a = direct_reference(&proof, &region_a.young, 0, DirectKind::Boxed);
        assert_eq!(
            region_b.validate_direct(reference_a),
            Err(DirectProjectionRejection::OutsideDirectSpaces)
        );
    }
}
