//! Inactive compact RegionSet storage-kernel tournament.
//!
//! This module measures authority and backing organizations without creating
//! a production owner or performing raw allocation. The retained candidates
//! require a custom allocation kernel, so this packet stops at checked layout
//! planning, a safe exact-start observation, and failure-conserving semantic
//! tests.

use core::mem::size_of;
use std::alloc::Layout;

use super::super::term_domain::PublicationTargetMarker;
use super::super::{
    ExecutionWordProof, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS,
    ObjectStorageWord,
};
use super::AttachmentSlotState;

/// Tournament disposition of an authority or storage organization.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetKernelDisposition {
    /// The organization violates at least one mandatory law.
    Rejected,
    /// The organization remains as a mechanically distinct falsification
    /// control.
    RetainedControl,
    /// The organization leads the next unsafe design review but is not
    /// selected for production.
    RetainedLeader,
}

/// Evidence state for one candidate property.
///
/// This distinguishes a property exercised by concrete safe code from a
/// property that only a future raw kernel is expected or required to provide.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetKernelEvidence {
    /// Concrete code in the current packet or an existing authority path
    /// mechanically establishes the property.
    Proved,
    /// The candidate design projects the property, but no implementation
    /// mechanically establishes it.
    Projected,
    /// The property remains a mandatory admission obligation with no
    /// sufficient implementation evidence.
    Unproven,
    /// Concrete structure or source inspection shows that the property does
    /// not hold.
    Disproved,
}

/// Authority organization considered by the compact storage tournament.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetAuthorityCandidate {
    /// Full marker lent through a higher-ranked callback.
    FullMarkerHigherRankedCallback,
    /// Full marker reached through an owner-borrowing RAII scope.
    FullMarkerBorrowedScope,
    /// Generation and epoch paired only with a generative lifetime brand.
    CompactMarkerGenerativeBrand,
    /// Generation and epoch treated as sufficient by construction convention.
    ClockConvention,
}

/// Property report for one authority organization.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetAuthorityCandidateReport {
    /// Candidate measured by this report.
    pub candidate: RegionSetAuthorityCandidate,
    /// Always-live marker bytes in the owner core.
    pub marker_bytes: usize,
    /// Evidence that the marker durably names the exact term domain.
    pub exact_domain_stamp: RegionSetKernelEvidence,
    /// Evidence that a foreign domain is rejected by identity rather than
    /// clock coincidence.
    pub rejects_foreign_domain: RegionSetKernelEvidence,
    /// Evidence that owner generation and scope epoch remain separate
    /// full-width nonwrapping clocks.
    pub separate_full_width_clocks: RegionSetKernelEvidence,
    /// Evidence that authority is tied to a nonescaping owner borrow.
    pub nonescaping_owner_borrow: RegionSetKernelEvidence,
    /// Evidence that the complete mechanism can be expressed without unsafe
    /// Rust.
    pub safe_rust: RegionSetKernelEvidence,
    /// Current tournament disposition. Retention is not production selection.
    pub disposition: RegionSetKernelDisposition,
}

/// Backing organization considered by the compact storage tournament.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageCandidate {
    /// Standard safe `Vec`, boxed slice, or `SmallVec` owners.
    StandardSafeOwners,
    /// Third-party one-word thin vector owners.
    ThirdPartyThinOwners,
    /// Three DREAM-local one-word backing owners.
    ThreeCustomThinOwners,
    /// A full marker plus one thin pointer to a separate unified backing.
    UnifiedBoxedCore,
    /// One allocation containing the full marker, descriptor, and all backing
    /// sections.
    CoallocatedOwner,
    /// Fixed-capacity or separately chained backing blocks.
    FixedOrSegmentedBacking,
    /// A large virtual address reservation used as the stable direct range.
    VirtualAddressReservation,
}

/// Property report for one backing organization.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetStorageCandidateReport {
    /// Candidate measured by this report.
    pub candidate: RegionSetStorageCandidate,
    /// Requested always-live owner-core bytes when that value is concrete.
    pub owner_core_bytes: Option<usize>,
    /// Evidence that an empty requested layout has no direct or cold backing.
    pub zero_empty_backing: RegionSetKernelEvidence,
    /// Evidence that one semantically valid contiguous object can be
    /// represented without a toy capacity.
    pub arbitrary_contiguous_object: RegionSetKernelEvidence,
    /// Evidence that real backing growth returns typed allocation failure.
    pub typed_fallible_growth: RegionSetKernelEvidence,
    /// Evidence that real direct addresses stay stable outside an explicit
    /// stopped relocation transaction.
    pub stable_direct_addresses: RegionSetKernelEvidence,
    /// Evidence that young, old, and cold logical geometry is represented
    /// independently.
    pub independent_logical_geometry: RegionSetKernelEvidence,
    /// Evidence that one physical section can grow without relocating the
    /// other sections.
    pub independent_physical_growth: RegionSetKernelEvidence,
    /// Evidence that actual cold backing allocation remains lazy.
    pub lazy_cold_storage: RegionSetKernelEvidence,
    /// Evidence that an implemented direct and cold projection has statically
    /// bounded depth.
    pub bounded_projection_depth: RegionSetKernelEvidence,
    /// Evidence that the complete organization can be implemented entirely in
    /// safe Rust.
    pub safe_rust: RegionSetKernelEvidence,
    /// Evidence that the real ownership kernel is present and locally
    /// auditable in DREAM rather than hidden in a dependency.
    pub locally_auditable_ownership: RegionSetKernelEvidence,
    /// Current tournament disposition. Retention is not production selection.
    pub disposition: RegionSetKernelDisposition,
}

#[repr(C)]
struct UnifiedBoxedCoreLayout {
    marker: PublicationTargetMarker,
    backing: Option<Box<UnifiedBackingLayout>>,
}

struct UnifiedBackingLayout {
    _opaque: ObjectStorageWord,
}

#[repr(C)]
struct CoallocatedOwnerHeaderLayout {
    marker: PublicationTargetMarker,
    layout_state: u64,
}

#[repr(C)]
struct RegionSetStorageDescriptorLayout {
    young_len: usize,
    young_capacity: usize,
    old_len: usize,
    old_capacity: usize,
    cold_len: usize,
    cold_capacity: usize,
}

/// Which logical RegionSet section rejected a checked layout request.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageSection {
    /// Young direct word space.
    Young,
    /// Old direct word space.
    Old,
    /// Cold attachment directory.
    Cold,
}

/// Which geometry field exceeded its execution-word semantic domain.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageExtent {
    /// Live logical length.
    Length,
    /// Reserved logical capacity.
    Capacity,
}

/// Logical lengths and capacities used to plan one compact backing.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionSetStorageGeometry {
    /// Live young direct words.
    pub young_len: usize,
    /// Reserved young direct words.
    pub young_capacity: usize,
    /// Live old direct words.
    pub old_len: usize,
    /// Reserved old direct words.
    pub old_capacity: usize,
    /// Live cold attachment slots.
    pub cold_len: usize,
    /// Reserved cold attachment slots.
    pub cold_capacity: usize,
}

impl RegionSetStorageGeometry {
    const fn is_empty(self) -> bool {
        self.young_capacity == 0 && self.old_capacity == 0 && self.cold_capacity == 0
    }
}

/// Typed rejection from checked compact-backing layout planning or observation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageKernelRejection {
    /// A logical length exceeds the requested capacity.
    LengthExceedsCapacity {
        /// Section whose length is invalid.
        section: RegionSetStorageSection,
        /// Requested logical length.
        len: usize,
        /// Requested capacity.
        capacity: usize,
    },
    /// A length or capacity is representable by `Layout` but not by the frozen
    /// execution-word coordinate domain.
    SemanticLimitExceeded {
        /// Section whose coordinate domain was exceeded.
        section: RegionSetStorageSection,
        /// Geometry field that exceeded the domain.
        extent: RegionSetStorageExtent,
        /// Rejected value.
        requested: usize,
        /// Inclusive semantic maximum.
        maximum: usize,
    },
    /// Packed metadata length arithmetic overflowed.
    ArithmeticOverflow,
    /// The platform cannot represent the requested allocation layout.
    InvalidAllocationLayout,
    /// Checked layout planning is defined only for the two retained backing
    /// organizations.
    CandidateNotRetained {
        /// Rejected candidate passed to the planner.
        candidate: RegionSetStorageCandidate,
    },
    /// The safe observation vector could not reserve its requested storage.
    AllocationFailure,
}

/// Requested size and alignment of one allocation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetAllocationLayout {
    /// Requested bytes after final alignment padding.
    pub bytes: usize,
    /// Required allocation alignment.
    pub alignment: usize,
}

impl From<Layout> for RegionSetAllocationLayout {
    fn from(layout: Layout) -> Self {
        Self {
            bytes: layout.size(),
            alignment: layout.align(),
        }
    }
}

/// Offset and requested bytes of one co-located backing section.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetLayoutSection {
    /// Byte offset from the start of the containing storage allocation.
    pub offset: usize,
    /// Requested section bytes before following-section padding.
    pub bytes: usize,
}

/// Checked layout plan for one retained compact storage candidate.
///
/// This value performs no allocation and grants no pointer provenance. For the
/// unified control, `owner_allocation` and `storage_allocation` name distinct
/// allocations. For the coallocated leader, both signatures name the same
/// allocation when storage is inhabited.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetStorageLayoutPlan {
    /// Candidate planned by this value.
    pub candidate: RegionSetStorageCandidate,
    /// Logical geometry encoded by the in-allocation descriptor.
    pub geometry: RegionSetStorageGeometry,
    /// Allocation containing the full authority marker and owner header.
    pub owner_allocation: RegionSetAllocationLayout,
    /// Allocation containing backing sections, absent for an empty owner.
    pub storage_allocation: Option<RegionSetAllocationLayout>,
    /// Whether storage shares the owner allocation.
    pub storage_shares_owner_allocation: bool,
    /// Number of live owner plus backing allocations.
    pub live_allocations: usize,
    /// Checked sum of distinct requested live allocation bytes.
    pub total_requested_bytes: usize,
    /// Direct-word pointer dereferences from the `ProcessHeap` handle.
    pub direct_indirection_depth: usize,
    /// Cold-slot pointer dereferences from the `ProcessHeap` handle.
    pub cold_slot_indirection_depth: usize,
    /// Cold-payload pointer dereferences from the `ProcessHeap` handle.
    pub cold_payload_indirection_depth: usize,
    /// `Arc` operations on one direct projection.
    pub direct_path_arc_operations: usize,
    /// Owner header inside coallocated storage. The unified control keeps its
    /// owner core in the separate owner allocation.
    pub owner_header: Option<RegionSetLayoutSection>,
    /// In-allocation logical geometry descriptor.
    pub descriptor: Option<RegionSetLayoutSection>,
    /// Young word backing.
    pub young_words: Option<RegionSetLayoutSection>,
    /// Packed two-bit-per-word young exact-start metadata.
    pub young_starts: Option<RegionSetLayoutSection>,
    /// Old word backing.
    pub old_words: Option<RegionSetLayoutSection>,
    /// Packed two-bit-per-word old exact-start metadata.
    pub old_starts: Option<RegionSetLayoutSection>,
    /// Cold slot backing.
    pub cold_slots: Option<RegionSetLayoutSection>,
}

impl RegionSetStorageLayoutPlan {
    /// Reconstruct the storage allocation layout solely from the retained
    /// candidate and logical descriptor values.
    ///
    /// # Errors
    ///
    /// Returns the same checked geometry or platform-layout rejection as the
    /// original plan.
    pub fn reconstruct_storage_layout(
        self,
    ) -> Result<Option<RegionSetAllocationLayout>, RegionSetStorageKernelRejection> {
        Ok(plan_storage_layout(self.candidate, self.geometry)?.storage_allocation)
    }
}

/// Closed exact-start states used by the safe index observation.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum RegionSetObservedStartShape {
    /// This word is not an object start.
    NotStart = 0,
    /// This word starts a boxed object.
    Boxed = 1,
    /// This word starts a cons cell.
    Cons = 2,
}

impl RegionSetObservedStartShape {
    const fn from_bits(bits: u8) -> Option<Self> {
        match bits {
            0 => Some(Self::NotStart),
            1 => Some(Self::Boxed),
            2 => Some(Self::Cons),
            _ => None,
        }
    }
}

/// Safe paired dense and packed exact-start indexes used only for observation.
#[doc(hidden)]
pub struct RegionSetStartIndexObservation {
    dense: Vec<u8>,
    packed: Vec<u8>,
}

impl RegionSetStartIndexObservation {
    /// Number of indexed direct words.
    #[must_use]
    pub fn len(&self) -> usize {
        self.dense.len()
    }

    /// Whether the observation contains no words.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.dense.is_empty()
    }

    /// Requested bytes used by the dense byte-per-word control.
    #[must_use]
    pub fn dense_requested_bytes(&self) -> usize {
        self.dense.len()
    }

    /// Requested bytes used by the packed two-bit candidate.
    #[must_use]
    pub fn packed_requested_bytes(&self) -> usize {
        self.packed.len()
    }

    /// Read one dense control state in constant work.
    #[must_use]
    pub fn dense_shape(&self, word_index: usize) -> Option<RegionSetObservedStartShape> {
        RegionSetObservedStartShape::from_bits(*self.dense.get(word_index)?)
    }

    /// Read one packed candidate state in constant work.
    #[must_use]
    pub fn packed_shape(&self, word_index: usize) -> Option<RegionSetObservedStartShape> {
        if word_index >= self.dense.len() {
            return None;
        }
        let byte = *self.packed.get(word_index / 4)?;
        RegionSetObservedStartShape::from_bits((byte >> ((word_index % 4) * 2)) & 0b11)
    }
}

impl ExecutionWordProof {
    /// Report every authority organization considered by the joined compact
    /// storage tournament.
    #[doc(hidden)]
    #[must_use]
    pub fn region_set_authority_candidate_reports(&self) -> [RegionSetAuthorityCandidateReport; 4] {
        let full_marker_bytes = size_of::<PublicationTargetMarker>();
        [
            RegionSetAuthorityCandidateReport {
                candidate: RegionSetAuthorityCandidate::FullMarkerHigherRankedCallback,
                marker_bytes: full_marker_bytes,
                exact_domain_stamp: RegionSetKernelEvidence::Proved,
                rejects_foreign_domain: RegionSetKernelEvidence::Proved,
                separate_full_width_clocks: RegionSetKernelEvidence::Proved,
                nonescaping_owner_borrow: RegionSetKernelEvidence::Proved,
                safe_rust: RegionSetKernelEvidence::Proved,
                disposition: RegionSetKernelDisposition::RetainedLeader,
            },
            RegionSetAuthorityCandidateReport {
                candidate: RegionSetAuthorityCandidate::FullMarkerBorrowedScope,
                marker_bytes: full_marker_bytes,
                exact_domain_stamp: RegionSetKernelEvidence::Projected,
                rejects_foreign_domain: RegionSetKernelEvidence::Projected,
                separate_full_width_clocks: RegionSetKernelEvidence::Projected,
                nonescaping_owner_borrow: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Projected,
                disposition: RegionSetKernelDisposition::RetainedControl,
            },
            RegionSetAuthorityCandidateReport {
                candidate: RegionSetAuthorityCandidate::CompactMarkerGenerativeBrand,
                marker_bytes: 2 * size_of::<u64>(),
                exact_domain_stamp: RegionSetKernelEvidence::Disproved,
                rejects_foreign_domain: RegionSetKernelEvidence::Disproved,
                separate_full_width_clocks: RegionSetKernelEvidence::Projected,
                nonescaping_owner_borrow: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Projected,
                disposition: RegionSetKernelDisposition::Rejected,
            },
            RegionSetAuthorityCandidateReport {
                candidate: RegionSetAuthorityCandidate::ClockConvention,
                marker_bytes: 2 * size_of::<u64>(),
                exact_domain_stamp: RegionSetKernelEvidence::Disproved,
                rejects_foreign_domain: RegionSetKernelEvidence::Disproved,
                separate_full_width_clocks: RegionSetKernelEvidence::Projected,
                nonescaping_owner_borrow: RegionSetKernelEvidence::Disproved,
                safe_rust: RegionSetKernelEvidence::Projected,
                disposition: RegionSetKernelDisposition::Rejected,
            },
        ]
    }

    /// Report every backing organization considered by the joined compact
    /// storage tournament.
    #[doc(hidden)]
    #[must_use]
    pub fn region_set_storage_candidate_reports(&self) -> [RegionSetStorageCandidateReport; 7] {
        [
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::StandardSafeOwners,
                owner_core_bytes: Some(
                    size_of::<PublicationTargetMarker>() + 3 * size_of::<Vec<u8>>(),
                ),
                zero_empty_backing: RegionSetKernelEvidence::Proved,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Proved,
                typed_fallible_growth: RegionSetKernelEvidence::Proved,
                stable_direct_addresses: RegionSetKernelEvidence::Projected,
                independent_logical_geometry: RegionSetKernelEvidence::Proved,
                independent_physical_growth: RegionSetKernelEvidence::Proved,
                lazy_cold_storage: RegionSetKernelEvidence::Proved,
                bounded_projection_depth: RegionSetKernelEvidence::Proved,
                safe_rust: RegionSetKernelEvidence::Proved,
                locally_auditable_ownership: RegionSetKernelEvidence::Proved,
                disposition: RegionSetKernelDisposition::Rejected,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::ThirdPartyThinOwners,
                owner_core_bytes: Some(
                    size_of::<PublicationTargetMarker>() + 3 * size_of::<usize>(),
                ),
                zero_empty_backing: RegionSetKernelEvidence::Proved,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Proved,
                typed_fallible_growth: RegionSetKernelEvidence::Disproved,
                stable_direct_addresses: RegionSetKernelEvidence::Disproved,
                independent_logical_geometry: RegionSetKernelEvidence::Proved,
                independent_physical_growth: RegionSetKernelEvidence::Proved,
                lazy_cold_storage: RegionSetKernelEvidence::Proved,
                bounded_projection_depth: RegionSetKernelEvidence::Proved,
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: RegionSetKernelEvidence::Disproved,
                disposition: RegionSetKernelDisposition::Rejected,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::ThreeCustomThinOwners,
                owner_core_bytes: Some(
                    size_of::<PublicationTargetMarker>() + 3 * size_of::<usize>(),
                ),
                zero_empty_backing: RegionSetKernelEvidence::Projected,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Projected,
                typed_fallible_growth: RegionSetKernelEvidence::Unproven,
                stable_direct_addresses: RegionSetKernelEvidence::Unproven,
                independent_logical_geometry: RegionSetKernelEvidence::Projected,
                independent_physical_growth: RegionSetKernelEvidence::Projected,
                lazy_cold_storage: RegionSetKernelEvidence::Projected,
                bounded_projection_depth: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: RegionSetKernelEvidence::Unproven,
                disposition: RegionSetKernelDisposition::Rejected,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::UnifiedBoxedCore,
                owner_core_bytes: Some(size_of::<UnifiedBoxedCoreLayout>()),
                zero_empty_backing: RegionSetKernelEvidence::Proved,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Projected,
                typed_fallible_growth: RegionSetKernelEvidence::Unproven,
                stable_direct_addresses: RegionSetKernelEvidence::Unproven,
                independent_logical_geometry: RegionSetKernelEvidence::Proved,
                independent_physical_growth: RegionSetKernelEvidence::Disproved,
                lazy_cold_storage: RegionSetKernelEvidence::Projected,
                bounded_projection_depth: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: RegionSetKernelEvidence::Unproven,
                disposition: RegionSetKernelDisposition::RetainedControl,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::CoallocatedOwner,
                owner_core_bytes: Some(size_of::<CoallocatedOwnerHeaderLayout>()),
                zero_empty_backing: RegionSetKernelEvidence::Proved,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Projected,
                typed_fallible_growth: RegionSetKernelEvidence::Unproven,
                stable_direct_addresses: RegionSetKernelEvidence::Unproven,
                independent_logical_geometry: RegionSetKernelEvidence::Proved,
                independent_physical_growth: RegionSetKernelEvidence::Disproved,
                lazy_cold_storage: RegionSetKernelEvidence::Projected,
                bounded_projection_depth: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: RegionSetKernelEvidence::Unproven,
                disposition: RegionSetKernelDisposition::RetainedLeader,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::FixedOrSegmentedBacking,
                owner_core_bytes: None,
                zero_empty_backing: RegionSetKernelEvidence::Projected,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Disproved,
                typed_fallible_growth: RegionSetKernelEvidence::Projected,
                stable_direct_addresses: RegionSetKernelEvidence::Projected,
                independent_logical_geometry: RegionSetKernelEvidence::Projected,
                independent_physical_growth: RegionSetKernelEvidence::Projected,
                lazy_cold_storage: RegionSetKernelEvidence::Projected,
                bounded_projection_depth: RegionSetKernelEvidence::Disproved,
                safe_rust: RegionSetKernelEvidence::Projected,
                locally_auditable_ownership: RegionSetKernelEvidence::Projected,
                disposition: RegionSetKernelDisposition::Rejected,
            },
            RegionSetStorageCandidateReport {
                candidate: RegionSetStorageCandidate::VirtualAddressReservation,
                owner_core_bytes: None,
                zero_empty_backing: RegionSetKernelEvidence::Disproved,
                arbitrary_contiguous_object: RegionSetKernelEvidence::Projected,
                typed_fallible_growth: RegionSetKernelEvidence::Unproven,
                stable_direct_addresses: RegionSetKernelEvidence::Projected,
                independent_logical_geometry: RegionSetKernelEvidence::Disproved,
                independent_physical_growth: RegionSetKernelEvidence::Disproved,
                lazy_cold_storage: RegionSetKernelEvidence::Disproved,
                bounded_projection_depth: RegionSetKernelEvidence::Projected,
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: RegionSetKernelEvidence::Unproven,
                disposition: RegionSetKernelDisposition::Rejected,
            },
        ]
    }

    /// Produce a checked layout plan for a retained compact candidate.
    ///
    /// # Errors
    ///
    /// Rejects execution-word semantic-limit violations, inconsistent logical
    /// lengths, arithmetic overflow, and layouts the target allocator cannot
    /// represent.
    pub fn plan_region_set_storage(
        &self,
        candidate: RegionSetStorageCandidate,
        geometry: RegionSetStorageGeometry,
    ) -> Result<RegionSetStorageLayoutPlan, RegionSetStorageKernelRejection> {
        plan_storage_layout(candidate, geometry)
    }

    /// Build paired safe exact-start indexes for load-independent comparison.
    ///
    /// # Errors
    ///
    /// Returns a typed allocation failure if either observation buffer cannot
    /// reserve its exact requested size.
    pub fn observe_region_set_start_index(
        &self,
        shapes: &[RegionSetObservedStartShape],
    ) -> Result<RegionSetStartIndexObservation, RegionSetStorageKernelRejection> {
        let packed_len = packed_start_bytes(shapes.len())?;
        let mut dense = Vec::new();
        dense
            .try_reserve_exact(shapes.len())
            .map_err(|_| RegionSetStorageKernelRejection::AllocationFailure)?;
        dense.extend(shapes.iter().map(|shape| *shape as u8));

        let mut packed = Vec::new();
        packed
            .try_reserve_exact(packed_len)
            .map_err(|_| RegionSetStorageKernelRejection::AllocationFailure)?;
        packed.resize(packed_len, 0_u8);
        for (word_index, shape) in shapes.iter().copied().enumerate() {
            packed[word_index / 4] |= (shape as u8) << ((word_index % 4) * 2);
        }
        Ok(RegionSetStartIndexObservation { dense, packed })
    }
}

fn validate_geometry(
    geometry: RegionSetStorageGeometry,
) -> Result<(), RegionSetStorageKernelRejection> {
    let max_direct_words = MAX_PROCESS_HEAP_WORDS as usize;
    let max_cold_slots = MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize;
    for (section, len, capacity, maximum) in [
        (
            RegionSetStorageSection::Young,
            geometry.young_len,
            geometry.young_capacity,
            max_direct_words,
        ),
        (
            RegionSetStorageSection::Old,
            geometry.old_len,
            geometry.old_capacity,
            max_direct_words,
        ),
        (
            RegionSetStorageSection::Cold,
            geometry.cold_len,
            geometry.cold_capacity,
            max_cold_slots,
        ),
    ] {
        if len > maximum {
            return Err(RegionSetStorageKernelRejection::SemanticLimitExceeded {
                section,
                extent: RegionSetStorageExtent::Length,
                requested: len,
                maximum,
            });
        }
        if capacity > maximum {
            return Err(RegionSetStorageKernelRejection::SemanticLimitExceeded {
                section,
                extent: RegionSetStorageExtent::Capacity,
                requested: capacity,
                maximum,
            });
        }
        if len > capacity {
            return Err(RegionSetStorageKernelRejection::LengthExceedsCapacity {
                section,
                len,
                capacity,
            });
        }
    }
    Ok(())
}

fn packed_start_bytes(words: usize) -> Result<usize, RegionSetStorageKernelRejection> {
    words
        .checked_add(3)
        .map(|rounded| rounded / 4)
        .ok_or(RegionSetStorageKernelRejection::ArithmeticOverflow)
}

fn array_layout<T>(count: usize) -> Result<Layout, RegionSetStorageKernelRejection> {
    Layout::array::<T>(count).map_err(|_| RegionSetStorageKernelRejection::InvalidAllocationLayout)
}

fn extend_layout(
    current: Layout,
    section: Layout,
) -> Result<(Layout, RegionSetLayoutSection), RegionSetStorageKernelRejection> {
    let bytes = section.size();
    current
        .extend(section)
        .map(|(layout, offset)| (layout, RegionSetLayoutSection { offset, bytes }))
        .map_err(|_| RegionSetStorageKernelRejection::InvalidAllocationLayout)
}

fn plan_storage_layout(
    candidate: RegionSetStorageCandidate,
    geometry: RegionSetStorageGeometry,
) -> Result<RegionSetStorageLayoutPlan, RegionSetStorageKernelRejection> {
    validate_geometry(geometry)?;
    if !matches!(
        candidate,
        RegionSetStorageCandidate::UnifiedBoxedCore | RegionSetStorageCandidate::CoallocatedOwner
    ) {
        return Err(RegionSetStorageKernelRejection::CandidateNotRetained { candidate });
    }

    let unified_owner = Layout::new::<UnifiedBoxedCoreLayout>();
    let coallocated_header = Layout::new::<CoallocatedOwnerHeaderLayout>();
    if geometry.is_empty() {
        let owner = match candidate {
            RegionSetStorageCandidate::UnifiedBoxedCore => unified_owner,
            RegionSetStorageCandidate::CoallocatedOwner => coallocated_header,
            _ => unreachable!("candidate was checked above"),
        };
        return Ok(RegionSetStorageLayoutPlan {
            candidate,
            geometry,
            owner_allocation: owner.into(),
            storage_allocation: None,
            storage_shares_owner_allocation: false,
            live_allocations: 1,
            total_requested_bytes: owner.size(),
            direct_indirection_depth: match candidate {
                RegionSetStorageCandidate::UnifiedBoxedCore => 2,
                RegionSetStorageCandidate::CoallocatedOwner => 1,
                _ => unreachable!("candidate was checked above"),
            },
            cold_slot_indirection_depth: match candidate {
                RegionSetStorageCandidate::UnifiedBoxedCore => 2,
                RegionSetStorageCandidate::CoallocatedOwner => 1,
                _ => unreachable!("candidate was checked above"),
            },
            cold_payload_indirection_depth: match candidate {
                RegionSetStorageCandidate::UnifiedBoxedCore => 3,
                RegionSetStorageCandidate::CoallocatedOwner => 2,
                _ => unreachable!("candidate was checked above"),
            },
            direct_path_arc_operations: 0,
            owner_header: None,
            descriptor: None,
            young_words: None,
            young_starts: None,
            old_words: None,
            old_starts: None,
            cold_slots: None,
        });
    }

    let (mut storage, owner_header, descriptor) = match candidate {
        RegionSetStorageCandidate::UnifiedBoxedCore => (
            Layout::new::<RegionSetStorageDescriptorLayout>(),
            None,
            RegionSetLayoutSection {
                offset: 0,
                bytes: size_of::<RegionSetStorageDescriptorLayout>(),
            },
        ),
        RegionSetStorageCandidate::CoallocatedOwner => {
            let header = RegionSetLayoutSection {
                offset: 0,
                bytes: coallocated_header.size(),
            };
            let (layout, descriptor) = extend_layout(
                coallocated_header,
                Layout::new::<RegionSetStorageDescriptorLayout>(),
            )?;
            (layout, Some(header), descriptor)
        }
        _ => unreachable!("candidate was checked above"),
    };

    let (next, young_words) = extend_layout(
        storage,
        array_layout::<ObjectStorageWord>(geometry.young_capacity)?,
    )?;
    storage = next;
    let (next, young_starts) = extend_layout(
        storage,
        array_layout::<u8>(packed_start_bytes(geometry.young_capacity)?)?,
    )?;
    storage = next;
    let (next, old_words) = extend_layout(
        storage,
        array_layout::<ObjectStorageWord>(geometry.old_capacity)?,
    )?;
    storage = next;
    let (next, old_starts) = extend_layout(
        storage,
        array_layout::<u8>(packed_start_bytes(geometry.old_capacity)?)?,
    )?;
    storage = next;
    let (next, cold_slots) = extend_layout(
        storage,
        array_layout::<AttachmentSlotState>(geometry.cold_capacity)?,
    )?;
    storage = next.pad_to_align();

    let storage_signature = RegionSetAllocationLayout::from(storage);
    let (
        owner_allocation,
        storage_shares_owner_allocation,
        live_allocations,
        total_requested_bytes,
    ) = match candidate {
        RegionSetStorageCandidate::UnifiedBoxedCore => {
            let total = unified_owner
                .size()
                .checked_add(storage.size())
                .ok_or(RegionSetStorageKernelRejection::ArithmeticOverflow)?;
            (unified_owner.into(), false, 2, total)
        }
        RegionSetStorageCandidate::CoallocatedOwner => (storage_signature, true, 1, storage.size()),
        _ => unreachable!("candidate was checked above"),
    };

    Ok(RegionSetStorageLayoutPlan {
        candidate,
        geometry,
        owner_allocation,
        storage_allocation: Some(storage_signature),
        storage_shares_owner_allocation,
        live_allocations,
        total_requested_bytes,
        direct_indirection_depth: match candidate {
            RegionSetStorageCandidate::UnifiedBoxedCore => 2,
            RegionSetStorageCandidate::CoallocatedOwner => 1,
            _ => unreachable!("candidate was checked above"),
        },
        cold_slot_indirection_depth: match candidate {
            RegionSetStorageCandidate::UnifiedBoxedCore => 2,
            RegionSetStorageCandidate::CoallocatedOwner => 1,
            _ => unreachable!("candidate was checked above"),
        },
        cold_payload_indirection_depth: match candidate {
            RegionSetStorageCandidate::UnifiedBoxedCore => 3,
            RegionSetStorageCandidate::CoallocatedOwner => 2,
            _ => unreachable!("candidate was checked above"),
        },
        direct_path_arc_operations: 0,
        owner_header,
        descriptor: Some(descriptor),
        young_words: Some(young_words),
        young_starts: Some(young_starts),
        old_words: Some(old_words),
        old_starts: Some(old_starts),
        cold_slots: Some(cold_slots),
    })
}

const _: () = assert!(size_of::<UnifiedBoxedCoreLayout>() == 32);
const _: () = assert!(size_of::<CoallocatedOwnerHeaderLayout>() == 32);
const _: () = assert!(size_of::<RegionSetStorageDescriptorLayout>() == 48);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_word::execution_word_proof;
    use proptest::prelude::*;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum RelocationFault {
        Plan,
        Allocate,
        Rewrite,
        BeforeSwap,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct OracleReceipt {
        domain: u64,
        owner_generation: u64,
        scope_epoch: u64,
        slot_generation: u64,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct OracleRoot {
        backing: u64,
        word: usize,
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct RelocationOracle {
        young: Vec<u64>,
        old: Vec<u64>,
        cold: Vec<u64>,
        backing: u64,
        roots: Vec<OracleRoot>,
        receipt: OracleReceipt,
    }

    impl RelocationOracle {
        fn relocate_young(
            &mut self,
            requested_capacity: usize,
            fault: Option<RelocationFault>,
        ) -> Result<Vec<&'static str>, RelocationFault> {
            if fault == Some(RelocationFault::Plan) {
                return Err(RelocationFault::Plan);
            }
            let mut candidate = Vec::new();
            if fault == Some(RelocationFault::Allocate) {
                return Err(RelocationFault::Allocate);
            }
            candidate
                .try_reserve_exact(requested_capacity)
                .map_err(|_| RelocationFault::Allocate)?;
            candidate.extend_from_slice(&self.young);
            let old_backing = self.backing;
            let new_backing = old_backing.checked_add(1).ok_or(RelocationFault::Plan)?;
            if fault == Some(RelocationFault::Rewrite) {
                return Err(RelocationFault::Rewrite);
            }
            let mut rewritten_roots = self.roots.clone();
            for root in &mut rewritten_roots {
                if root.backing == old_backing {
                    root.backing = new_backing;
                }
            }
            if fault == Some(RelocationFault::BeforeSwap) {
                return Err(RelocationFault::BeforeSwap);
            }
            self.young = candidate;
            self.roots = rewritten_roots;
            self.backing = new_backing;
            Ok(vec![
                "candidate-allocated",
                "old-readable-during-rewrite",
                "roots-rewritten",
                "owner-swapped",
                "old-retired",
            ])
        }
    }

    #[test]
    fn authority_table_keeps_exact_domain_identity_in_both_retained_forms() {
        let [callback, scope, brand, convention] =
            execution_word_proof().region_set_authority_candidate_reports();
        assert_eq!(callback.marker_bytes, 24);
        assert_eq!(
            callback.disposition,
            RegionSetKernelDisposition::RetainedLeader
        );
        assert_eq!(callback.exact_domain_stamp, RegionSetKernelEvidence::Proved);
        assert_eq!(
            callback.rejects_foreign_domain,
            RegionSetKernelEvidence::Proved
        );
        assert_eq!(
            callback.nonescaping_owner_borrow,
            RegionSetKernelEvidence::Proved
        );
        assert_eq!(scope.marker_bytes, 24);
        assert_eq!(
            scope.disposition,
            RegionSetKernelDisposition::RetainedControl
        );
        assert_eq!(scope.exact_domain_stamp, RegionSetKernelEvidence::Projected);
        assert_eq!(
            scope.nonescaping_owner_borrow,
            RegionSetKernelEvidence::Projected
        );
        assert_eq!(brand.exact_domain_stamp, RegionSetKernelEvidence::Disproved);
        assert_eq!(
            brand.rejects_foreign_domain,
            RegionSetKernelEvidence::Disproved
        );
        assert_eq!(brand.disposition, RegionSetKernelDisposition::Rejected);
        assert_eq!(
            convention.nonescaping_owner_borrow,
            RegionSetKernelEvidence::Disproved
        );
        assert_eq!(convention.disposition, RegionSetKernelDisposition::Rejected);
    }

    #[test]
    fn storage_table_retains_distinct_unified_and_coallocated_shapes() {
        let reports = execution_word_proof().region_set_storage_candidate_reports();
        let unified = reports
            .iter()
            .find(|report| report.candidate == RegionSetStorageCandidate::UnifiedBoxedCore)
            .unwrap();
        let coallocated = reports
            .iter()
            .find(|report| report.candidate == RegionSetStorageCandidate::CoallocatedOwner)
            .unwrap();
        assert_eq!(unified.owner_core_bytes, Some(32));
        assert_eq!(coallocated.owner_core_bytes, Some(32));
        assert_eq!(
            unified.disposition,
            RegionSetKernelDisposition::RetainedControl
        );
        assert_eq!(
            coallocated.disposition,
            RegionSetKernelDisposition::RetainedLeader
        );
        for retained in [unified, coallocated] {
            assert_eq!(retained.zero_empty_backing, RegionSetKernelEvidence::Proved);
            assert_eq!(
                retained.independent_logical_geometry,
                RegionSetKernelEvidence::Proved
            );
            assert_eq!(
                retained.arbitrary_contiguous_object,
                RegionSetKernelEvidence::Projected
            );
            assert_eq!(
                retained.typed_fallible_growth,
                RegionSetKernelEvidence::Unproven
            );
            assert_eq!(
                retained.stable_direct_addresses,
                RegionSetKernelEvidence::Unproven
            );
            assert_eq!(
                retained.independent_physical_growth,
                RegionSetKernelEvidence::Disproved
            );
            assert_eq!(retained.safe_rust, RegionSetKernelEvidence::Disproved);
            assert_eq!(
                retained.locally_auditable_ownership,
                RegionSetKernelEvidence::Unproven
            );
        }

        for rejected in reports.iter().filter(|report| {
            !matches!(
                report.candidate,
                RegionSetStorageCandidate::UnifiedBoxedCore
                    | RegionSetStorageCandidate::CoallocatedOwner
            )
        }) {
            assert_eq!(rejected.disposition, RegionSetKernelDisposition::Rejected);
        }
    }

    #[test]
    fn empty_retained_candidates_request_one_header_and_no_backing() {
        for candidate in [
            RegionSetStorageCandidate::UnifiedBoxedCore,
            RegionSetStorageCandidate::CoallocatedOwner,
        ] {
            let plan = execution_word_proof()
                .plan_region_set_storage(candidate, RegionSetStorageGeometry::default())
                .unwrap();
            assert_eq!(plan.owner_allocation.bytes, 32);
            assert_eq!(plan.storage_allocation, None);
            assert_eq!(plan.live_allocations, 1);
            assert_eq!(plan.total_requested_bytes, 32);
            assert_eq!(plan.reconstruct_storage_layout().unwrap(), None);
        }
    }

    #[test]
    fn retained_layouts_are_mechanically_distinct_and_reconstructible() {
        let geometry = RegionSetStorageGeometry {
            young_len: 5,
            young_capacity: 8,
            old_len: 2,
            old_capacity: 4,
            cold_len: 1,
            cold_capacity: 2,
        };
        let unified = execution_word_proof()
            .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)
            .unwrap();
        let coallocated = execution_word_proof()
            .plan_region_set_storage(RegionSetStorageCandidate::CoallocatedOwner, geometry)
            .unwrap();

        assert_eq!(unified.owner_allocation.bytes, 32);
        assert_eq!(unified.live_allocations, 2);
        assert!(!unified.storage_shares_owner_allocation);
        assert_eq!(unified.direct_indirection_depth, 2);
        assert_eq!(unified.cold_slot_indirection_depth, 2);
        assert_eq!(unified.cold_payload_indirection_depth, 3);
        assert_eq!(unified.direct_path_arc_operations, 0);
        assert_eq!(unified.owner_header, None);
        assert_eq!(unified.descriptor.unwrap().offset, 0);

        assert_eq!(coallocated.live_allocations, 1);
        assert!(coallocated.storage_shares_owner_allocation);
        assert_eq!(coallocated.direct_indirection_depth, 1);
        assert_eq!(coallocated.cold_slot_indirection_depth, 1);
        assert_eq!(coallocated.cold_payload_indirection_depth, 2);
        assert_eq!(coallocated.direct_path_arc_operations, 0);
        assert_eq!(coallocated.owner_header.unwrap().offset, 0);
        assert_eq!(coallocated.descriptor.unwrap().offset, 32);
        assert_eq!(
            coallocated.owner_allocation,
            coallocated.storage_allocation.unwrap()
        );
        assert_eq!(
            coallocated.total_requested_bytes,
            unified.total_requested_bytes
        );
        assert_eq!(
            unified.reconstruct_storage_layout().unwrap(),
            unified.storage_allocation
        );
        assert_eq!(
            coallocated.reconstruct_storage_layout().unwrap(),
            coallocated.storage_allocation
        );

        assert_eq!(
            unified.young_words.unwrap().bytes,
            8 * size_of::<ObjectStorageWord>()
        );
        assert_eq!(unified.young_starts.unwrap().bytes, 2);
        assert_eq!(unified.old_starts.unwrap().bytes, 1);
        assert_eq!(
            unified.cold_slots.unwrap().bytes,
            2 * size_of::<AttachmentSlotState>()
        );
    }

    #[test]
    fn checked_planner_rejects_nonretained_candidates_and_invalid_lengths() {
        assert_eq!(
            execution_word_proof().plan_region_set_storage(
                RegionSetStorageCandidate::StandardSafeOwners,
                RegionSetStorageGeometry::default(),
            ),
            Err(RegionSetStorageKernelRejection::CandidateNotRetained {
                candidate: RegionSetStorageCandidate::StandardSafeOwners,
            })
        );
        let invalid = RegionSetStorageGeometry {
            young_len: 2,
            young_capacity: 1,
            ..RegionSetStorageGeometry::default()
        };
        assert_eq!(
            execution_word_proof()
                .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, invalid,),
            Err(RegionSetStorageKernelRejection::LengthExceedsCapacity {
                section: RegionSetStorageSection::Young,
                len: 2,
                capacity: 1,
            })
        );
        let overflow = RegionSetStorageGeometry {
            young_capacity: usize::MAX,
            ..RegionSetStorageGeometry::default()
        };
        assert_eq!(
            execution_word_proof()
                .plan_region_set_storage(RegionSetStorageCandidate::CoallocatedOwner, overflow,),
            Err(RegionSetStorageKernelRejection::SemanticLimitExceeded {
                section: RegionSetStorageSection::Young,
                extent: RegionSetStorageExtent::Capacity,
                requested: usize::MAX,
                maximum: MAX_PROCESS_HEAP_WORDS as usize,
            })
        );
    }

    #[test]
    fn checked_planner_enforces_every_execution_word_geometry_boundary() {
        let direct_max = MAX_PROCESS_HEAP_WORDS as usize;
        let cold_max = MAX_EXECUTION_EXTERNAL_OWNER_SLOT as usize;
        let exact_maximum = RegionSetStorageGeometry {
            young_len: direct_max,
            young_capacity: direct_max,
            old_len: direct_max,
            old_capacity: direct_max,
            cold_len: cold_max,
            cold_capacity: cold_max,
        };
        for candidate in [
            RegionSetStorageCandidate::UnifiedBoxedCore,
            RegionSetStorageCandidate::CoallocatedOwner,
        ] {
            execution_word_proof()
                .plan_region_set_storage(candidate, exact_maximum)
                .unwrap();
        }

        let direct_too_large = direct_max.checked_add(1).unwrap();
        let cold_too_large = cold_max.checked_add(1).unwrap();
        let cases = [
            (
                RegionSetStorageGeometry {
                    young_len: direct_too_large,
                    young_capacity: direct_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Young,
                RegionSetStorageExtent::Length,
                direct_too_large,
                direct_max,
            ),
            (
                RegionSetStorageGeometry {
                    young_capacity: direct_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Young,
                RegionSetStorageExtent::Capacity,
                direct_too_large,
                direct_max,
            ),
            (
                RegionSetStorageGeometry {
                    old_len: direct_too_large,
                    old_capacity: direct_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Old,
                RegionSetStorageExtent::Length,
                direct_too_large,
                direct_max,
            ),
            (
                RegionSetStorageGeometry {
                    old_capacity: direct_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Old,
                RegionSetStorageExtent::Capacity,
                direct_too_large,
                direct_max,
            ),
            (
                RegionSetStorageGeometry {
                    cold_len: cold_too_large,
                    cold_capacity: cold_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Cold,
                RegionSetStorageExtent::Length,
                cold_too_large,
                cold_max,
            ),
            (
                RegionSetStorageGeometry {
                    cold_capacity: cold_too_large,
                    ..RegionSetStorageGeometry::default()
                },
                RegionSetStorageSection::Cold,
                RegionSetStorageExtent::Capacity,
                cold_too_large,
                cold_max,
            ),
        ];
        for (geometry, section, extent, requested, maximum) in cases {
            assert_eq!(
                execution_word_proof().plan_region_set_storage(
                    RegionSetStorageCandidate::CoallocatedOwner,
                    geometry,
                ),
                Err(RegionSetStorageKernelRejection::SemanticLimitExceeded {
                    section,
                    extent,
                    requested,
                    maximum,
                })
            );
        }
    }

    #[test]
    fn checked_planner_has_no_toy_object_capacity_and_keeps_sections_independent() {
        let largest_flat_object_words = MAX_PROCESS_HEAP_WORDS as usize;
        for candidate in [
            RegionSetStorageCandidate::UnifiedBoxedCore,
            RegionSetStorageCandidate::CoallocatedOwner,
        ] {
            let maximum = execution_word_proof()
                .plan_region_set_storage(
                    candidate,
                    RegionSetStorageGeometry {
                        young_len: largest_flat_object_words,
                        young_capacity: largest_flat_object_words,
                        ..RegionSetStorageGeometry::default()
                    },
                )
                .unwrap();
            assert_eq!(
                maximum.young_words.unwrap().bytes,
                largest_flat_object_words * size_of::<ObjectStorageWord>()
            );
        }

        let base = RegionSetStorageGeometry {
            young_len: 5,
            young_capacity: 8,
            old_len: 2,
            old_capacity: 4,
            cold_len: 1,
            cold_capacity: 2,
        };
        let proof = execution_word_proof();
        let original = proof
            .plan_region_set_storage(RegionSetStorageCandidate::CoallocatedOwner, base)
            .unwrap();
        let young_grown = proof
            .plan_region_set_storage(
                RegionSetStorageCandidate::CoallocatedOwner,
                RegionSetStorageGeometry {
                    young_capacity: 16,
                    ..base
                },
            )
            .unwrap();
        let old_grown = proof
            .plan_region_set_storage(
                RegionSetStorageCandidate::CoallocatedOwner,
                RegionSetStorageGeometry {
                    old_capacity: 16,
                    ..base
                },
            )
            .unwrap();
        let cold_grown = proof
            .plan_region_set_storage(
                RegionSetStorageCandidate::CoallocatedOwner,
                RegionSetStorageGeometry {
                    cold_capacity: 16,
                    ..base
                },
            )
            .unwrap();

        assert_eq!(
            young_grown.old_words.unwrap().bytes,
            original.old_words.unwrap().bytes
        );
        assert_eq!(
            young_grown.cold_slots.unwrap().bytes,
            original.cold_slots.unwrap().bytes
        );
        assert_eq!(
            old_grown.young_words.unwrap().bytes,
            original.young_words.unwrap().bytes
        );
        assert_eq!(
            old_grown.cold_slots.unwrap().bytes,
            original.cold_slots.unwrap().bytes
        );
        assert_eq!(
            cold_grown.young_words.unwrap().bytes,
            original.young_words.unwrap().bytes
        );
        assert_eq!(
            cold_grown.old_words.unwrap().bytes,
            original.old_words.unwrap().bytes
        );
    }

    #[test]
    fn stopped_relocation_faults_preserve_state_and_receipt_identity() {
        let original = RelocationOracle {
            young: vec![10, 20, 30],
            old: vec![40, 50],
            cold: vec![60],
            backing: 7,
            roots: vec![
                OracleRoot {
                    backing: 7,
                    word: 0,
                },
                OracleRoot {
                    backing: 7,
                    word: 2,
                },
            ],
            receipt: OracleReceipt {
                domain: 11,
                owner_generation: 13,
                scope_epoch: 17,
                slot_generation: 19,
            },
        };
        for fault in [
            RelocationFault::Plan,
            RelocationFault::Allocate,
            RelocationFault::Rewrite,
            RelocationFault::BeforeSwap,
        ] {
            let mut failed = original.clone();
            assert_eq!(failed.relocate_young(8, Some(fault)), Err(fault));
            assert_eq!(failed, original);
        }

        let mut moved = original.clone();
        let events = moved.relocate_young(8, None).unwrap();
        assert_eq!(
            events,
            [
                "candidate-allocated",
                "old-readable-during-rewrite",
                "roots-rewritten",
                "owner-swapped",
                "old-retired",
            ]
        );
        assert_eq!(moved.backing, 8);
        assert!(moved.roots.iter().all(|root| root.backing == 8));
        assert_eq!(moved.old, original.old);
        assert_eq!(moved.cold, original.cold);
        assert_eq!(moved.receipt, original.receipt);
    }

    proptest! {
        #[test]
        fn packed_index_matches_dense_control(raw in proptest::collection::vec(0_u8..3, 0..4096)) {
            let shapes: Vec<_> = raw
                .iter()
                .map(|value| match value {
                    0 => RegionSetObservedStartShape::NotStart,
                    1 => RegionSetObservedStartShape::Boxed,
                    _ => RegionSetObservedStartShape::Cons,
                })
                .collect();
            let observation = execution_word_proof()
                .observe_region_set_start_index(&shapes)
                .unwrap();
            prop_assert_eq!(observation.len(), shapes.len());
            for (word_index, expected) in shapes.iter().copied().enumerate() {
                prop_assert_eq!(observation.dense_shape(word_index), Some(expected));
                prop_assert_eq!(observation.packed_shape(word_index), Some(expected));
            }
            prop_assert_eq!(observation.dense_shape(shapes.len()), None);
            prop_assert_eq!(observation.packed_shape(shapes.len()), None);
            prop_assert_eq!(
                observation.packed_requested_bytes(),
                shapes.len().saturating_add(3) / 4
            );
        }
    }
}
