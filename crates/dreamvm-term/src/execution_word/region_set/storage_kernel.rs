//! Inactive compact RegionSet storage-kernel tournament.
//!
//! This module measures authority and backing organizations without creating
//! a production owner. The default build stops at checked layout planning, a
//! safe exact-start observation, and failure-conserving semantic tests. ADR
//! 0046's direct, default-off evidence feature additionally instantiates only
//! B4 in the locally audited raw module below.

#[cfg(feature = "unsafe-region-set-storage-tournament")]
use core::marker::PhantomData;
use core::mem::size_of;
use std::alloc::Layout;
#[cfg(feature = "unsafe-region-set-storage-tournament")]
use std::rc::Rc;

use super::super::term_domain::PublicationTargetMarker;
#[cfg(feature = "unsafe-region-set-storage-tournament")]
use super::super::term_domain::{SchedulerTermLease, TermDomainClockRejection};
use super::super::{
    ExecutionWordProof, MAX_EXECUTION_EXTERNAL_OWNER_SLOT, MAX_PROCESS_HEAP_WORDS,
    ObjectStorageWord,
};
#[cfg(feature = "unsafe-region-set-storage-tournament")]
use super::super::{RegionOwnerGeneration, TermScopeEpoch};
use super::AttachmentSlotState;

#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[allow(
    unsafe_code,
    reason = "ADR 0046 confines the raw RegionSet evidence kernel to this module"
)]
#[path = "storage_kernel_raw.rs"]
mod storage_kernel_raw;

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

/// Which real allocation boundary the B4 evidence kernel reached.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageEvidenceAllocation {
    /// The 32-byte marker and backing-pointer core.
    OwnerCore,
    /// The separate unified descriptor and section backing.
    UnifiedBacking,
}

/// Why the checked allocation shim returned a typed allocation failure.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageEvidenceAllocationFailure {
    /// Deterministic refusal injected inside the allocation shim.
    InjectedShimRefusal,
    /// The system allocator returned null for a nonzero checked layout.
    SystemAllocatorNull,
}

/// Which borrowed B4 input disagreed with its checked logical length.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageEvidenceInputKind {
    /// Inert direct words.
    Words,
    /// Exact-start shapes paired with those words.
    Starts,
}

/// Deterministic prepublication or pre-swap failure point.
///
/// Progress values count completed elements or packed index bytes. Zero fails
/// before the first write and the section length fails after its final write.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageEvidenceFaultPoint {
    /// Fail before checked layout planning.
    Plan,
    /// Fail before the owner-core allocator call.
    OwnerAllocation,
    /// Fail before the unified-backing allocator call.
    StorageAllocation,
    /// Fail after the checked in-allocation descriptor is initialized.
    DescriptorInitialization,
    /// Fail after this many young words are initialized.
    YoungWordInitialization {
        /// Completed word count.
        completed: usize,
    },
    /// Fail after this many packed young-start bytes are initialized.
    YoungStartInitialization {
        /// Completed packed-byte count.
        completed: usize,
    },
    /// Fail after this many old words are initialized.
    OldWordInitialization {
        /// Completed word count.
        completed: usize,
    },
    /// Fail after this many packed old-start bytes are initialized.
    OldStartInitialization {
        /// Completed packed-byte count.
        completed: usize,
    },
    /// Fail after this many cold slots are initialized.
    ColdSlotInitialization {
        /// Completed slot count.
        completed: usize,
    },
    /// Fail after a complete backing exists but before marker mint and owner
    /// publication.
    BeforePublication,
    /// Fail after a complete stopped-growth replacement exists but before its
    /// one pointer swap.
    BeforeSwap,
}

/// Typed terminal from the B4 evidence-only storage lifecycle.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RegionSetStorageEvidenceRejection {
    /// The approved safe planner rejected the request.
    Layout(RegionSetStorageKernelRejection),
    /// One input slice does not match the corresponding live length.
    InputLengthMismatch {
        /// Logical section whose input is inconsistent.
        section: RegionSetStorageSection,
        /// Input family that is inconsistent.
        input: RegionSetStorageEvidenceInputKind,
        /// Exact live length from the geometry.
        expected: usize,
        /// Supplied slice length.
        actual: usize,
    },
    /// Stopped growth attempted to change a live logical length.
    LiveLengthChanged {
        /// Logical section whose live length changed.
        section: RegionSetStorageSection,
        /// Current live length.
        current: usize,
        /// Requested live length.
        requested: usize,
    },
    /// Stopped growth attempted to shrink a physical capacity.
    CapacityShrink {
        /// Logical section whose capacity shrank.
        section: RegionSetStorageSection,
        /// Current capacity.
        current: usize,
        /// Requested capacity.
        requested: usize,
    },
    /// Stopped growth requested no larger section.
    NoCapacityGrowth,
    /// A fault point does not exist for this operation or checked geometry.
    InvalidFaultPoint {
        /// Rejected injection point.
        fault: RegionSetStorageEvidenceFaultPoint,
    },
    /// Deterministic evidence fault fired at its named boundary.
    InjectedFault {
        /// Injected boundary.
        fault: RegionSetStorageEvidenceFaultPoint,
    },
    /// The real allocator returned null for a nonzero checked layout.
    AllocationFailure {
        /// Allocation boundary that failed.
        allocation: RegionSetStorageEvidenceAllocation,
        /// Exact requested layout passed to the allocator.
        layout: RegionSetAllocationLayout,
        /// Exact terminal observed by the allocation shim.
        failure: RegionSetStorageEvidenceAllocationFailure,
    },
    /// The exact term-domain owner or scope clock rejected marker minting.
    TermDomain(TermDomainClockRejection),
    /// The in-allocation descriptor signature is not the B4 evidence format.
    DescriptorSignatureMismatch,
    /// The descriptor names another storage candidate.
    DescriptorCandidateMismatch {
        /// Raw candidate byte found in the descriptor.
        found: u8,
    },
    /// The initialized descriptor bytes do not match their address-independent
    /// canonical checksum.
    DescriptorChecksumMismatch,
    /// Canonical geometry or alignment could not be encoded in the descriptor.
    DescriptorEncoding,
    /// Reconstructed descriptor geometry no longer passes the safe planner.
    DescriptorGeometry(RegionSetStorageKernelRejection),
    /// Descriptor reconstruction did not reproduce the allocated layout.
    DeallocationLayoutMismatch {
        /// Layout used for the successful allocation.
        allocated: RegionSetAllocationLayout,
        /// Layout reconstructed from the checked descriptor.
        reconstructed: RegionSetAllocationLayout,
    },
    /// A growth commit did not make the prepared backing observable through
    /// the 32-byte core.
    CoreBackingCommitMismatch {
        /// Whether the prepared replacement was inhabited.
        expected_inhabited: bool,
        /// Whether the core resolved an inhabited backing.
        observed_inhabited: bool,
        /// Whether the core named the exact prepared replacement.
        prepared_observed: bool,
    },
    /// The current B4 packet can preserve only its own pristine vacant cold
    /// slots; no attachment publication authority exists in this feature.
    ColdSlotNotVacant {
        /// Zero-based slot whose state was not the evidence-only vacant form.
        index: usize,
    },
    /// Exact allocation or work accounting could not advance without wrap.
    AccountingOverflow,
}

#[cfg(feature = "unsafe-region-set-storage-tournament")]
impl From<RegionSetStorageKernelRejection> for RegionSetStorageEvidenceRejection {
    fn from(rejection: RegionSetStorageKernelRejection) -> Self {
        Self::Layout(rejection)
    }
}

#[cfg(feature = "unsafe-region-set-storage-tournament")]
impl From<TermDomainClockRejection> for RegionSetStorageEvidenceRejection {
    fn from(rejection: TermDomainClockRejection) -> Self {
        Self::TermDomain(rejection)
    }
}

/// Exact requested-byte and work ledger for one B4 evidence lifetime.
///
/// The allocator fields record calls and `Layout::size()` values presented to
/// the global allocator. They do not claim allocator headers, usable size,
/// reserved virtual memory, or RSS. The latter two fields remain `None` until
/// a platform-specific observer can report them without inference.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RegionSetStorageEvidenceAllocatorSnapshot {
    /// Calls presented to the evidence allocation shim, including refusals.
    pub allocation_attempts: usize,
    /// Deterministic shim refusals or null system-allocation terminals.
    pub allocation_refusals: usize,
    /// Successful allocator calls.
    pub allocation_calls: usize,
    /// Completed deallocator calls.
    pub deallocation_calls: usize,
    /// Sum of requested bytes passed to successful allocator calls.
    pub requested_bytes_allocated: usize,
    /// Sum of requested bytes passed to completed deallocator calls.
    pub requested_bytes_deallocated: usize,
    /// Currently live raw allocations.
    pub live_allocations: usize,
    /// Currently live requested bytes.
    pub live_requested_bytes: usize,
    /// Maximum simultaneous raw allocation count.
    pub peak_live_allocations: usize,
    /// Maximum simultaneous requested bytes.
    pub peak_live_requested_bytes: usize,
    /// Measured bytes in the actual live B4 owner-core representation.
    pub candidate_owner_core_bytes: usize,
    /// Measured bytes in the first published backing, or zero for empty.
    pub candidate_initial_backing_bytes: usize,
    /// Measured backing bytes currently reachable through the core.
    pub candidate_current_backing_bytes: usize,
    /// Peak measured owner plus backing bytes, including stopped overlap.
    pub candidate_peak_live_requested_bytes: usize,
    /// Destination word slots initialized in fresh allocation storage.
    pub destination_word_initializations: usize,
    /// Word values initialized without reading a prior live backing.
    pub fresh_word_value_initializations: usize,
    /// Live word values copied from the backing reached through the core.
    pub live_word_copies: usize,
    /// Packed start-index bytes initialized in fresh allocation storage.
    pub destination_start_byte_initializations: usize,
    /// Start shapes initialized without reading a prior live backing.
    pub fresh_start_shape_initializations: usize,
    /// Live start shapes copied from the backing reached through the core.
    pub live_start_shape_copies: usize,
    /// Destination cold slots initialized in fresh allocation storage.
    pub destination_cold_slot_initializations: usize,
    /// Cold slots initialized without reading a prior live backing.
    pub fresh_cold_slot_initializations: usize,
    /// Live cold-slot cursors copied from the backing reached through the core.
    pub live_cold_slot_copies: usize,
    /// Safe observation calls made through the nonescaping scope.
    pub observation_calls: usize,
    /// Loads of the current backing field from the 32-byte core.
    pub core_backing_loads: usize,
    /// Validated descriptor reads from current or retiring backing.
    pub descriptor_reads: usize,
    /// Word, start-byte, or cold-slot payload reads.
    pub payload_reads: usize,
    /// Direct word-pointer resolutions, including both stability probes.
    pub pointer_resolutions: usize,
    /// Stopped growth operations attempted after geometry validation.
    pub growth_operations: usize,
    /// Normal successful evidence core backing-pointer commits.
    pub core_pointer_swaps: usize,
    /// Real publication markers minted after preparation.
    pub marker_mints: usize,
    /// Marker claims checked against a scheduler lease.
    pub marker_claims: usize,
    /// Minted weak markers dropped during explicit evidence retirement.
    pub marker_weak_drops: usize,
    /// Strong or weak reference-count retains/releases on direct projection.
    /// Marker pointer comparison does not change a reference count.
    pub direct_path_arc_retain_release_operations: usize,
    /// Successful descriptor-to-deallocation-layout reconstructions.
    pub deallocation_layout_reconstructions: usize,
    /// Backings intentionally left unreclaimed after invariant corruption.
    pub quarantined_allocations: usize,
    /// Harness-observed requested bytes intentionally left unreclaimed.
    pub quarantined_requested_bytes: usize,
    /// Platform-observed usable bytes, unavailable in this portable packet.
    pub allocator_usable_bytes: Option<usize>,
    /// Platform-observed reserved bytes, unavailable in this portable packet.
    pub allocator_reserved_bytes: Option<usize>,
    /// Whether work counters remain exact rather than saturated.
    pub work_accounting_exact: bool,
}

#[cfg(feature = "unsafe-region-set-storage-tournament")]
impl RegionSetStorageEvidenceAllocatorSnapshot {
    /// Whether every successful allocation has one matching deallocation and
    /// requested-byte conservation is exact.
    #[must_use]
    pub const fn is_fully_retired(self) -> bool {
        self.allocation_calls == self.deallocation_calls
            && self.requested_bytes_allocated == self.requested_bytes_deallocated
            && self.live_allocations == 0
            && self.live_requested_bytes == 0
            && self.quarantined_allocations == 0
            && self.quarantined_requested_bytes == 0
    }
}

/// Borrowed initialization values for one B4 evidence owner.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub struct RegionSetB4EvidenceInput<'input> {
    /// Checked logical lengths and capacities.
    pub geometry: RegionSetStorageGeometry,
    /// Live young direct words.
    pub young_words: &'input [ObjectStorageWord],
    /// Exact-start shapes paired with live young words.
    pub young_starts: &'input [RegionSetObservedStartShape],
    /// Live old direct words.
    pub old_words: &'input [ObjectStorageWord],
    /// Exact-start shapes paired with live old words.
    pub old_starts: &'input [RegionSetObservedStartShape],
}

/// Exact owner and lexical-scope identity retained across stopped B4 growth.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetStorageEvidenceAuthority {
    /// Nonzero RegionSet owner generation.
    pub owner_generation: RegionOwnerGeneration,
    /// Independent nonzero lexical scope epoch.
    pub scope_epoch: TermScopeEpoch,
}

/// Construction failure plus the fully retired raw-allocation ledger.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetStorageEvidenceFailure {
    /// Typed rejection that stopped publication.
    pub rejection: RegionSetStorageEvidenceRejection,
    /// Allocation ledger after every prepared owner has been retired.
    pub allocator: RegionSetStorageEvidenceAllocatorSnapshot,
}

/// Successful stopped-growth observation without exposing either address.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetStorageGrowthReport {
    /// Logical geometry before growth.
    pub previous: RegionSetStorageGeometry,
    /// Logical geometry after growth.
    pub replacement: RegionSetStorageGeometry,
    /// Whether two simultaneously live allocations proved physical relocation.
    pub backing_relocated: bool,
    /// Ledger after the old backing retired.
    pub allocator: RegionSetStorageEvidenceAllocatorSnapshot,
}

/// Nonescaping observation scope for one real B4 evidence lifetime.
///
/// This scope borrows the private one-word owner handle. Its methods return
/// copied inert values and reports only. It exposes no pointer, address
/// integer, backing-qualified borrow, raw layout, or production authority.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
pub struct RegionSetB4ObservationScope<'scope> {
    raw: &'scope mut storage_kernel_raw::B4Session,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Copied observer result paired with the ledger after owner retirement.
#[cfg(feature = "unsafe-region-set-storage-tournament")]
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RegionSetB4EvidenceRun<Observation> {
    /// Copied value returned by the nonescaping observer.
    pub observation: Observation,
    /// Cold evidence ledger after the private owner retired.
    pub allocator: RegionSetStorageEvidenceAllocatorSnapshot,
}

#[cfg(feature = "unsafe-region-set-storage-tournament")]
impl RegionSetB4ObservationScope<'_> {
    /// Current logical geometry reconstructed from the checked descriptor.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before observing
    /// backing contents.
    pub fn geometry(
        &mut self,
    ) -> Result<RegionSetStorageGeometry, RegionSetStorageEvidenceRejection> {
        self.raw.geometry()
    }

    /// Current exact requested-byte and work ledger.
    #[must_use]
    pub fn allocator_snapshot(&self) -> RegionSetStorageEvidenceAllocatorSnapshot {
        self.raw.allocator_snapshot()
    }

    /// Revalidate this core against one exact scheduler term-domain lease.
    ///
    /// # Errors
    ///
    /// Returns a term-domain mismatch when `lease` belongs to another domain.
    pub fn authority(
        &mut self,
        lease: &SchedulerTermLease,
    ) -> Result<RegionSetStorageEvidenceAuthority, TermDomainClockRejection> {
        self.raw.authority(lease)
    }

    /// Copy one live young word without exposing its backing address.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before reading payload.
    pub fn young_word(
        &mut self,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        self.raw.young_word(index)
    }

    /// Copy one live young exact-start shape.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before reading payload.
    pub fn young_start(
        &mut self,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        self.raw.young_start(index)
    }

    /// Copy one live old word without exposing its backing address.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before reading payload.
    pub fn old_word(
        &mut self,
        index: usize,
    ) -> Result<Option<ObjectStorageWord>, RegionSetStorageEvidenceRejection> {
        self.raw.old_word(index)
    }

    /// Copy one live old exact-start shape.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before reading payload.
    pub fn old_start(
        &mut self,
        index: usize,
    ) -> Result<Option<RegionSetObservedStartShape>, RegionSetStorageEvidenceRejection> {
        self.raw.old_start(index)
    }

    /// Whether one live cold slot remains in the evidence-only vacant state.
    ///
    /// # Errors
    ///
    /// Returns a descriptor, reconstruction, or occupied-slot rejection.
    pub fn cold_slot_is_vacant(
        &mut self,
        index: usize,
    ) -> Result<Option<bool>, RegionSetStorageEvidenceRejection> {
        self.raw.cold_slot_is_vacant(index)
    }

    /// Verify that two immediate projections resolve through the same live
    /// allocation without returning either address.
    ///
    /// # Errors
    ///
    /// Returns a descriptor or reconstruction rejection before comparison.
    pub fn young_projection_is_stable(
        &mut self,
        index: usize,
    ) -> Result<bool, RegionSetStorageEvidenceRejection> {
        self.raw.young_projection_is_stable(index)
    }

    /// Replace the unified backing while stopped, preserving live values,
    /// exact-start states, vacant cold-slot generations, and marker identity.
    ///
    /// # Errors
    ///
    /// Returns a typed geometry, allocation, injected-fault, descriptor, or
    /// accounting rejection before the single pointer swap. Failure leaves the
    /// original owner unchanged.
    pub fn grow_stopped(
        &mut self,
        geometry: RegionSetStorageGeometry,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
    ) -> Result<RegionSetStorageGrowthReport, RegionSetStorageEvidenceRejection> {
        self.raw.grow_stopped(geometry, fault)
    }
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
                typed_fallible_growth: if cfg!(feature = "unsafe-region-set-storage-tournament") {
                    RegionSetKernelEvidence::Proved
                } else {
                    RegionSetKernelEvidence::Unproven
                },
                stable_direct_addresses: if cfg!(feature = "unsafe-region-set-storage-tournament") {
                    RegionSetKernelEvidence::Proved
                } else {
                    RegionSetKernelEvidence::Unproven
                },
                independent_logical_geometry: RegionSetKernelEvidence::Proved,
                independent_physical_growth: RegionSetKernelEvidence::Disproved,
                lazy_cold_storage: RegionSetKernelEvidence::Projected,
                bounded_projection_depth: if cfg!(feature = "unsafe-region-set-storage-tournament")
                {
                    RegionSetKernelEvidence::Proved
                } else {
                    RegionSetKernelEvidence::Projected
                },
                safe_rust: RegionSetKernelEvidence::Disproved,
                locally_auditable_ownership: if cfg!(
                    feature = "unsafe-region-set-storage-tournament"
                ) {
                    RegionSetKernelEvidence::Proved
                } else {
                    RegionSetKernelEvidence::Unproven
                },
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

    /// Lend one real B4 allocation lifetime to a nonescaping observer.
    ///
    /// The higher-ranked callback cannot return the borrowed scope or anything
    /// tied to its owner. Only a copied observation leaves, after the private
    /// owner has retired. Unwinding the callback invokes the same private owner
    /// guard before the panic continues. This feature-only seam cannot enter a
    /// process, collector, mailbox, facade, or release composition.
    ///
    /// # Errors
    ///
    /// Returns a typed safe-planner, input, allocation, term-domain,
    /// descriptor, accounting, or deterministic-fault terminal. Every failure
    /// includes the fully retired requested-byte ledger.
    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    #[allow(
        clippy::result_large_err,
        reason = "the evidence failure carries its complete allocation and work ledger without allocating"
    )]
    pub fn with_region_set_b4_evidence<Observation: Copy>(
        &self,
        lease: &SchedulerTermLease,
        input: RegionSetB4EvidenceInput<'_>,
        fault: Option<RegionSetStorageEvidenceFaultPoint>,
        observe: impl for<'scope> FnOnce(RegionSetB4ObservationScope<'scope>) -> Observation,
    ) -> Result<RegionSetB4EvidenceRun<Observation>, RegionSetStorageEvidenceFailure> {
        storage_kernel_raw::B4Session::build(lease, input, fault).map(|mut raw| {
            let observation = observe(RegionSetB4ObservationScope {
                raw: &mut raw,
                _thread_bound: PhantomData,
            });
            let allocator = raw.retire();
            RegionSetB4EvidenceRun {
                observation,
                allocator,
            }
        })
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
    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    use crate::{
        TermDomainClockRejection, TermPublicationPhase, VmIdentityDomain, VmIdentityRuntimeOwner,
    };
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
                retained.independent_physical_growth,
                RegionSetKernelEvidence::Disproved
            );
            assert_eq!(retained.safe_rust, RegionSetKernelEvidence::Disproved);
        }
        let b4_raw = if cfg!(feature = "unsafe-region-set-storage-tournament") {
            RegionSetKernelEvidence::Proved
        } else {
            RegionSetKernelEvidence::Unproven
        };
        assert_eq!(unified.typed_fallible_growth, b4_raw);
        assert_eq!(unified.stable_direct_addresses, b4_raw);
        assert_eq!(unified.locally_auditable_ownership, b4_raw);
        assert_eq!(
            unified.bounded_projection_depth,
            if cfg!(feature = "unsafe-region-set-storage-tournament") {
                RegionSetKernelEvidence::Proved
            } else {
                RegionSetKernelEvidence::Projected
            }
        );
        assert_eq!(
            coallocated.typed_fallible_growth,
            RegionSetKernelEvidence::Unproven
        );
        assert_eq!(
            coallocated.stable_direct_addresses,
            RegionSetKernelEvidence::Unproven
        );
        assert_eq!(
            coallocated.locally_auditable_ownership,
            RegionSetKernelEvidence::Unproven
        );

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

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    fn assert_live_requested_byte_conservation(
        allocator: RegionSetStorageEvidenceAllocatorSnapshot,
        live_allocations: usize,
        live_requested_bytes: usize,
    ) {
        assert!(allocator.work_accounting_exact);
        assert_eq!(
            allocator
                .allocation_calls
                .checked_sub(allocator.deallocation_calls),
            Some(live_allocations)
        );
        assert_eq!(allocator.live_allocations, live_allocations);
        assert_eq!(
            allocator
                .requested_bytes_allocated
                .checked_sub(allocator.requested_bytes_deallocated),
            Some(live_requested_bytes)
        );
        assert_eq!(allocator.live_requested_bytes, live_requested_bytes);
        assert_eq!(allocator.allocator_usable_bytes, None);
        assert_eq!(allocator.allocator_reserved_bytes, None);
    }

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    #[test]
    fn b4_miri_lifecycle_growth_and_retirement_use_the_live_core() {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let foreign_runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_foreign_term_owner, foreign_lease) =
            foreign_runtime_owner.claim_term_domain_owner().unwrap();
        let proof = execution_word_proof();
        let young_words = [proof.object_word(11), proof.object_word(22)];
        let young_starts = [
            RegionSetObservedStartShape::Boxed,
            RegionSetObservedStartShape::NotStart,
        ];
        let old_words = [proof.object_word(33), proof.object_word(44)];
        let old_starts = [
            RegionSetObservedStartShape::Cons,
            RegionSetObservedStartShape::NotStart,
        ];
        let geometry = RegionSetStorageGeometry {
            young_len: 2,
            young_capacity: 3,
            old_len: 2,
            old_capacity: 3,
            cold_len: 2,
            cold_capacity: 3,
        };
        let grown = RegionSetStorageGeometry {
            young_capacity: 7,
            old_capacity: 5,
            cold_capacity: 6,
            ..geometry
        };
        let initial_plan = proof
            .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)
            .unwrap();
        let grown_plan = proof
            .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, grown)
            .unwrap();
        let before = lease.lifecycle_snapshot();
        let run = proof
            .with_region_set_b4_evidence(
                &lease,
                RegionSetB4EvidenceInput {
                    geometry,
                    young_words: &young_words,
                    young_starts: &young_starts,
                    old_words: &old_words,
                    old_starts: &old_starts,
                },
                None,
                |mut storage| {
                    let authority = storage.authority(&lease).unwrap();
                    assert_eq!(
                        storage.authority(&foreign_lease),
                        Err(TermDomainClockRejection::DomainMismatch)
                    );
                    assert_eq!(storage.geometry(), Ok(geometry));
                    for (index, expected) in young_words.iter().copied().enumerate() {
                        assert_eq!(storage.young_word(index), Ok(Some(expected)));
                        assert_eq!(storage.young_start(index), Ok(Some(young_starts[index])));
                        assert_eq!(storage.young_projection_is_stable(index), Ok(true));
                    }
                    for (index, expected) in old_words.iter().copied().enumerate() {
                        assert_eq!(storage.old_word(index), Ok(Some(expected)));
                        assert_eq!(storage.old_start(index), Ok(Some(old_starts[index])));
                    }
                    for index in 0..geometry.cold_len {
                        assert_eq!(storage.cold_slot_is_vacant(index), Ok(Some(true)));
                    }
                    let report = storage.grow_stopped(grown, None).unwrap();
                    assert_eq!(report.previous, geometry);
                    assert_eq!(report.replacement, grown);
                    assert!(report.backing_relocated);
                    assert_eq!(storage.authority(&lease).unwrap(), authority);
                    assert_eq!(storage.geometry(), Ok(grown));
                    for (index, expected) in young_words.iter().copied().enumerate() {
                        assert_eq!(storage.young_word(index), Ok(Some(expected)));
                        assert_eq!(storage.young_start(index), Ok(Some(young_starts[index])));
                    }
                    for (index, expected) in old_words.iter().copied().enumerate() {
                        assert_eq!(storage.old_word(index), Ok(Some(expected)));
                        assert_eq!(storage.old_start(index), Ok(Some(old_starts[index])));
                    }
                    let live = storage.allocator_snapshot();
                    assert_live_requested_byte_conservation(
                        live,
                        2,
                        grown_plan.total_requested_bytes,
                    );
                    assert_eq!(live.candidate_owner_core_bytes, 32);
                    assert_eq!(
                        live.candidate_initial_backing_bytes,
                        initial_plan.storage_allocation.unwrap().bytes
                    );
                    assert_eq!(
                        live.candidate_current_backing_bytes,
                        grown_plan.storage_allocation.unwrap().bytes
                    );
                    assert_eq!(
                        live.candidate_peak_live_requested_bytes,
                        32 + initial_plan.storage_allocation.unwrap().bytes
                            + grown_plan.storage_allocation.unwrap().bytes
                    );
                    assert_eq!(live.core_pointer_swaps, 1);
                    assert_eq!(live.destination_word_initializations, 18);
                    assert_eq!(live.fresh_word_value_initializations, 14);
                    assert_eq!(live.live_word_copies, 4);
                    assert_eq!(live.destination_start_byte_initializations, 6);
                    assert_eq!(live.fresh_start_shape_initializations, 14);
                    assert_eq!(live.live_start_shape_copies, 4);
                    assert_eq!(live.destination_cold_slot_initializations, 9);
                    assert_eq!(live.fresh_cold_slot_initializations, 6);
                    assert_eq!(live.live_cold_slot_copies, 3);
                    assert!(live.core_backing_loads > 0);
                    assert!(live.descriptor_reads > 0);
                    assert!(live.payload_reads > 0);
                    assert!(live.pointer_resolutions > 0);
                    (authority, report)
                },
            )
            .unwrap();
        assert!(run.allocator.is_fully_retired());
        assert_eq!(run.allocator.allocation_calls, 3);
        assert_eq!(run.allocator.deallocation_calls, 3);
        assert_eq!(run.allocator.deallocation_layout_reconstructions, 2);
        assert_eq!(run.allocator.marker_mints, 1);
        assert_eq!(run.allocator.marker_weak_drops, 1);
        assert_eq!(run.allocator.direct_path_arc_retain_release_operations, 0);
        let after = lease.lifecycle_snapshot();
        assert_eq!(
            after.region_owner_generations_issued,
            before.region_owner_generations_issued + 1
        );
        assert_eq!(
            after.term_scope_epochs_issued,
            before.term_scope_epochs_issued + 1
        );
    }

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    #[test]
    fn b4_miri_build_fault_matrix_covers_every_progress_boundary() {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let proof = execution_word_proof();
        let young_words = [proof.object_word(1), proof.object_word(2)];
        let starts = [
            RegionSetObservedStartShape::Boxed,
            RegionSetObservedStartShape::Cons,
        ];
        let old_words = [proof.object_word(3), proof.object_word(4)];
        let geometry = RegionSetStorageGeometry {
            young_len: 2,
            young_capacity: 5,
            old_len: 2,
            old_capacity: 4,
            cold_len: 2,
            cold_capacity: 4,
        };
        let input = RegionSetB4EvidenceInput {
            geometry,
            young_words: &young_words,
            young_starts: &starts,
            old_words: &old_words,
            old_starts: &starts,
        };
        let plan = proof
            .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, geometry)
            .unwrap();
        let mut faults = vec![
            RegionSetStorageEvidenceFaultPoint::Plan,
            RegionSetStorageEvidenceFaultPoint::OwnerAllocation,
            RegionSetStorageEvidenceFaultPoint::StorageAllocation,
            RegionSetStorageEvidenceFaultPoint::DescriptorInitialization,
        ];
        faults.extend((0..=geometry.young_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::YoungWordInitialization { completed }
        }));
        faults.extend((0..=plan.young_starts.unwrap().bytes).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::YoungStartInitialization { completed }
        }));
        faults.extend((0..=geometry.old_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::OldWordInitialization { completed }
        }));
        faults.extend((0..=plan.old_starts.unwrap().bytes).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::OldStartInitialization { completed }
        }));
        faults.extend((0..=geometry.cold_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed }
        }));
        faults.push(RegionSetStorageEvidenceFaultPoint::BeforePublication);

        let before = lease.lifecycle_snapshot();
        for fault in faults {
            let failure = proof
                .with_region_set_b4_evidence(&lease, input, Some(fault), |_| ())
                .unwrap_err();
            match fault {
                RegionSetStorageEvidenceFaultPoint::OwnerAllocation => assert!(matches!(
                    failure.rejection,
                    RegionSetStorageEvidenceRejection::AllocationFailure {
                        allocation: RegionSetStorageEvidenceAllocation::OwnerCore,
                        failure: RegionSetStorageEvidenceAllocationFailure::InjectedShimRefusal,
                        ..
                    }
                )),
                RegionSetStorageEvidenceFaultPoint::StorageAllocation => assert!(matches!(
                    failure.rejection,
                    RegionSetStorageEvidenceRejection::AllocationFailure {
                        allocation: RegionSetStorageEvidenceAllocation::UnifiedBacking,
                        failure: RegionSetStorageEvidenceAllocationFailure::InjectedShimRefusal,
                        ..
                    }
                )),
                _ => assert_eq!(
                    failure.rejection,
                    RegionSetStorageEvidenceRejection::InjectedFault { fault }
                ),
            }
            assert!(failure.allocator.is_fully_retired(), "fault: {fault:?}");
            assert!(failure.allocator.work_accounting_exact, "fault: {fault:?}");
            assert_eq!(failure.allocator.marker_mints, 0, "fault: {fault:?}");
            assert_eq!(lease.lifecycle_snapshot(), before, "fault: {fault:?}");
        }
    }

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    #[test]
    fn b4_miri_growth_fault_matrix_preserves_live_core_state() {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let proof = execution_word_proof();
        let young_words = [proof.object_word(101), proof.object_word(102)];
        let young_starts = [
            RegionSetObservedStartShape::Boxed,
            RegionSetObservedStartShape::NotStart,
        ];
        let old_words = [proof.object_word(201), proof.object_word(202)];
        let old_starts = [
            RegionSetObservedStartShape::Cons,
            RegionSetObservedStartShape::NotStart,
        ];
        let initial = RegionSetStorageGeometry {
            young_len: 2,
            young_capacity: 2,
            old_len: 2,
            old_capacity: 2,
            cold_len: 2,
            cold_capacity: 2,
        };
        let grown = RegionSetStorageGeometry {
            young_capacity: 5,
            old_capacity: 5,
            cold_capacity: 5,
            ..initial
        };
        let plan = proof
            .plan_region_set_storage(RegionSetStorageCandidate::UnifiedBoxedCore, grown)
            .unwrap();
        let mut faults = vec![
            RegionSetStorageEvidenceFaultPoint::Plan,
            RegionSetStorageEvidenceFaultPoint::StorageAllocation,
            RegionSetStorageEvidenceFaultPoint::DescriptorInitialization,
        ];
        faults.extend((0..=grown.young_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::YoungWordInitialization { completed }
        }));
        faults.extend((0..=plan.young_starts.unwrap().bytes).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::YoungStartInitialization { completed }
        }));
        faults.extend((0..=grown.old_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::OldWordInitialization { completed }
        }));
        faults.extend((0..=plan.old_starts.unwrap().bytes).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::OldStartInitialization { completed }
        }));
        faults.extend((0..=grown.cold_capacity).map(|completed| {
            RegionSetStorageEvidenceFaultPoint::ColdSlotInitialization { completed }
        }));
        faults.push(RegionSetStorageEvidenceFaultPoint::BeforeSwap);

        for fault in faults {
            let run = proof
                .with_region_set_b4_evidence(
                    &lease,
                    RegionSetB4EvidenceInput {
                        geometry: initial,
                        young_words: &young_words,
                        young_starts: &young_starts,
                        old_words: &old_words,
                        old_starts: &old_starts,
                    },
                    None,
                    |mut storage| {
                        let authority = storage.authority(&lease).unwrap();
                        let rejection = storage.grow_stopped(grown, Some(fault)).unwrap_err();
                        assert_eq!(storage.geometry(), Ok(initial));
                        assert_eq!(storage.authority(&lease).unwrap(), authority);
                        for (index, expected) in young_words.iter().copied().enumerate() {
                            assert_eq!(storage.young_word(index), Ok(Some(expected)));
                            assert_eq!(storage.young_start(index), Ok(Some(young_starts[index])));
                        }
                        for (index, expected) in old_words.iter().copied().enumerate() {
                            assert_eq!(storage.old_word(index), Ok(Some(expected)));
                            assert_eq!(storage.old_start(index), Ok(Some(old_starts[index])));
                        }
                        assert_eq!(storage.allocator_snapshot().core_pointer_swaps, 0);
                        rejection
                    },
                )
                .unwrap();
            match fault {
                RegionSetStorageEvidenceFaultPoint::StorageAllocation => assert!(matches!(
                    run.observation,
                    RegionSetStorageEvidenceRejection::AllocationFailure {
                        allocation: RegionSetStorageEvidenceAllocation::UnifiedBacking,
                        failure: RegionSetStorageEvidenceAllocationFailure::InjectedShimRefusal,
                        ..
                    }
                )),
                _ => assert_eq!(
                    run.observation,
                    RegionSetStorageEvidenceRejection::InjectedFault { fault }
                ),
            }
            assert!(run.allocator.is_fully_retired(), "fault: {fault:?}");
            assert_eq!(run.allocator.core_pointer_swaps, 0, "fault: {fault:?}");
        }
    }

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    #[test]
    fn b4_marker_failure_and_safe_rejections_allocate_or_retire_exactly() {
        let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
        let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
        let proof = execution_word_proof();
        let word = [proof.object_word(7)];
        let start = [RegionSetObservedStartShape::Boxed];
        let geometry = RegionSetStorageGeometry {
            young_len: 1,
            young_capacity: 2,
            old_len: 1,
            old_capacity: 2,
            cold_len: 1,
            cold_capacity: 2,
        };
        term_owner.begin_close();
        let before = lease.lifecycle_snapshot();
        assert_eq!(before.phase, TermPublicationPhase::Closing);
        let failure = proof
            .with_region_set_b4_evidence(
                &lease,
                RegionSetB4EvidenceInput {
                    geometry,
                    young_words: &word,
                    young_starts: &start,
                    old_words: &word,
                    old_starts: &start,
                },
                None,
                |_| (),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            RegionSetStorageEvidenceRejection::TermDomain(TermDomainClockRejection::Closing)
        );
        assert!(failure.allocator.is_fully_retired());
        assert_eq!(failure.allocator.allocation_calls, 2);
        assert_eq!(failure.allocator.deallocation_calls, 2);
        assert_eq!(failure.allocator.marker_mints, 0);
        assert_eq!(lease.lifecycle_snapshot(), before);

        let too_large = proof
            .with_region_set_b4_evidence(
                &lease,
                RegionSetB4EvidenceInput {
                    geometry: RegionSetStorageGeometry {
                        young_capacity: MAX_PROCESS_HEAP_WORDS as usize + 1,
                        ..RegionSetStorageGeometry::default()
                    },
                    young_words: &[],
                    young_starts: &[],
                    old_words: &[],
                    old_starts: &[],
                },
                None,
                |_| (),
            )
            .unwrap_err();
        assert!(matches!(
            too_large.rejection,
            RegionSetStorageEvidenceRejection::Layout(
                RegionSetStorageKernelRejection::SemanticLimitExceeded { .. }
            )
        ));
        assert_eq!(too_large.allocator.allocation_attempts, 0);

        let mismatch = proof
            .with_region_set_b4_evidence(
                &lease,
                RegionSetB4EvidenceInput {
                    geometry: RegionSetStorageGeometry {
                        young_len: 1,
                        young_capacity: 1,
                        ..RegionSetStorageGeometry::default()
                    },
                    young_words: &[],
                    young_starts: &[],
                    old_words: &[],
                    old_starts: &[],
                },
                None,
                |_| (),
            )
            .unwrap_err();
        assert!(matches!(
            mismatch.rejection,
            RegionSetStorageEvidenceRejection::InputLengthMismatch { .. }
        ));
        assert_eq!(mismatch.allocator.allocation_attempts, 0);
    }

    #[cfg(feature = "unsafe-region-set-storage-tournament")]
    proptest! {
        #[test]
        fn b4_raw_storage_matches_safe_planner_and_exact_start_oracle(
            young_raw in proptest::collection::vec(any::<u64>(), 0..16),
            old_raw in proptest::collection::vec(any::<u64>(), 0..16),
            young_spare in 0_usize..8,
            old_spare in 0_usize..8,
            cold_len in 0_usize..16,
            cold_spare in 0_usize..8,
        ) {
            let runtime_owner = VmIdentityRuntimeOwner::new(VmIdentityDomain::new());
            let (_term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            let proof = execution_word_proof();
            let young_words: Vec<_> = young_raw
                .iter()
                .copied()
                .map(|raw| proof.object_word(raw))
                .collect();
            let old_words: Vec<_> = old_raw
                .iter()
                .copied()
                .map(|raw| proof.object_word(raw))
                .collect();
            let shape = |raw: u64| match raw % 3 {
                0 => RegionSetObservedStartShape::NotStart,
                1 => RegionSetObservedStartShape::Boxed,
                _ => RegionSetObservedStartShape::Cons,
            };
            let young_starts: Vec<_> = young_raw.iter().copied().map(shape).collect();
            let old_starts: Vec<_> = old_raw.iter().copied().map(shape).collect();
            let geometry = RegionSetStorageGeometry {
                young_len: young_words.len(),
                young_capacity: young_words.len() + young_spare,
                old_len: old_words.len(),
                old_capacity: old_words.len() + old_spare,
                cold_len,
                cold_capacity: cold_len + cold_spare,
            };
            let young_oracle = proof.observe_region_set_start_index(&young_starts).unwrap();
            let old_oracle = proof.observe_region_set_start_index(&old_starts).unwrap();
            let run = proof
                .with_region_set_b4_evidence(
                    &lease,
                    RegionSetB4EvidenceInput {
                        geometry,
                        young_words: &young_words,
                        young_starts: &young_starts,
                        old_words: &old_words,
                        old_starts: &old_starts,
                    },
                    None,
                    |mut storage| {
                        assert_eq!(storage.geometry(), Ok(geometry));
                        for (index, raw) in young_raw.iter().copied().enumerate() {
                            assert_eq!(
                                storage.young_word(index).unwrap().map(|word| proof.object_bits(word)),
                                Some(raw)
                            );
                            assert_eq!(
                                storage.young_start(index).unwrap(),
                                young_oracle.packed_shape(index)
                            );
                        }
                        for (index, raw) in old_raw.iter().copied().enumerate() {
                            assert_eq!(
                                storage.old_word(index).unwrap().map(|word| proof.object_bits(word)),
                                Some(raw)
                            );
                            assert_eq!(
                                storage.old_start(index).unwrap(),
                                old_oracle.packed_shape(index)
                            );
                        }
                        for index in 0..cold_len {
                            assert_eq!(storage.cold_slot_is_vacant(index), Ok(Some(true)));
                        }
                    },
                )
                .unwrap();
            prop_assert!(run.allocator.is_fully_retired());
        }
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
