//! Consuming ownership for concrete external payload manifests.
//!
//! Each VM domain mints exact manifest generations. Builders acquire typed
//! carriers fallibly and seal them without copying or changing ownership.
//! Immutable manifests lend their original metadata and carriers; retirement
//! and VM teardown rely on ordinary Rust Drop. They grant no heap access,
//! root-scanning authority, force-close hook or attachment protocol.
//!
//! Conservation evidence and its release-family census compile only in tests.
//! Production retains generation exhaustion, terminal admission, exact carrier
//! ownership and truthful physical storage reporting. Concrete carrier
//! destructors must not unwind; surrounding construction remains unwind-safe.

use allocator_api2::vec::Vec as ManifestVec;
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
#[cfg(test)]
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use crate::VmIdentityDomain;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ExternalManifestStorageReport {
    pub(crate) requested_bytes: u64,
    pub(crate) requested_allocations: u64,
}

#[cfg(test)]
std::thread_local! {
    static TEST_COUNTER_RMWS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Largest owner slot representable by the selected execution word.
pub const MAX_EXTERNAL_OWNER_SLOT: u32 = (1 << 28) - 1;

/// External owner or lease family retained by one manifest entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalLeaseKind {
    /// Refcounted binary bytes or a compatibility binary owner.
    Binary,
    /// A DREAM or linked-native resource allocation.
    Resource,
    /// An opaque program retained by a magic reference.
    Magic,
    /// One exact module literal generation.
    Literal,
    /// One exact ordinary External Pid, Port, or Ref identity owner.
    ExternalIdentity,
    /// One exact immutable persistent-map Store.
    PersistentMap,
}

/// Fragment segment containing the descriptor edge that names a lease.
///
/// One entry represents one descriptor edge, not one deduplicated payload.
/// When descriptors in multiple segments retain the same refcounted payload,
/// the concrete adapter acquires one carrier per descriptor. Releasing one
/// segment then drops only its carrier while another segment's carrier keeps
/// the shared allocation alive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManifestSegment(u32);

impl ManifestSegment {
    /// Construct a segment identifier.
    #[must_use]
    pub const fn new(index: u32) -> Self {
        Self(index)
    }

    /// Return the zero-based segment index.
    #[must_use]
    pub const fn get(self) -> u32 {
        self.0
    }
}

/// Exact owner generation retained by a concrete lease carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalOwnerGeneration(NonZeroU64);

impl ExternalOwnerGeneration {
    /// Construct a nonzero concrete-owner generation.
    #[must_use]
    pub const fn new(generation: NonZeroU64) -> Self {
        Self(generation)
    }

    /// Return the nonzero generation.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Stable metadata associated with one concrete lease carrier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ManifestLeaseMetadata {
    kind: ExternalLeaseKind,
    owner_generation: ExternalOwnerGeneration,
    segment: ManifestSegment,
}

impl ManifestLeaseMetadata {
    /// Describe one concrete owner retained from `segment`.
    #[must_use]
    pub const fn new(
        kind: ExternalLeaseKind,
        owner_generation: ExternalOwnerGeneration,
        segment: ManifestSegment,
    ) -> Self {
        Self {
            kind,
            owner_generation,
            segment,
        }
    }

    /// Payload family retained by this entry.
    #[must_use]
    pub const fn kind(self) -> ExternalLeaseKind {
        self.kind
    }

    /// Exact generation of the concrete payload owner.
    #[must_use]
    pub const fn owner_generation(self) -> ExternalOwnerGeneration {
        self.owner_generation
    }

    /// Fragment segment whose descriptor names this entry.
    #[must_use]
    pub const fn segment(self) -> ManifestSegment {
        self.segment
    }
}

/// Nonzero identity of one entry within a manifest generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManifestLeaseId(NonZeroU32);

impl ManifestLeaseId {
    fn from_index(index: usize) -> Option<Self> {
        let one_based = index.checked_add(1)?;
        let value = u32::try_from(one_based).ok()?;
        Some(Self(NonZeroU32::new(value)?))
    }

    /// Return the one-based entry identity.
    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }

    pub(crate) const fn from_raw_for_fragment_join(value: NonZeroU32) -> Self {
        Self(value)
    }
}

/// Nonzero generation of one manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManifestGeneration(NonZeroU64);

impl ManifestGeneration {
    /// Return the nonzero generation.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Why a manifest domain could not mint a new authority generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestDomainError {
    /// The VM lifecycle is terminal.
    Terminal,
    /// The nonzero generation space reached `u64::MAX` and never wraps.
    GenerationExhausted,
}

impl fmt::Display for ManifestDomainError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Terminal => formatter.write_str("external-manifest VM domain is terminal"),
            Self::GenerationExhausted => {
                formatter.write_str("external-manifest generation space is exhausted")
            }
        }
    }
}

impl std::error::Error for ManifestDomainError {}

#[derive(Debug)]
enum GenerationCursor {
    Running(NonZeroU64),
    Exhausted,
    Terminal,
}

#[cfg(test)]
#[derive(Default)]
struct DomainCounters {
    acquired_binary: AtomicU64,
    acquired_resource: AtomicU64,
    acquired_magic: AtomicU64,
    acquired_literal: AtomicU64,
    acquired_external_identity: AtomicU64,
    acquired_persistent_map: AtomicU64,
    released_binary: AtomicU64,
    released_resource: AtomicU64,
    released_magic: AtomicU64,
    released_literal: AtomicU64,
    released_external_identity: AtomicU64,
    released_persistent_map: AtomicU64,
    ownership_transitions: AtomicU64,
    aborted_builders: AtomicU64,
    retired_manifests: AtomicU64,
    vm_teardowns: AtomicU64,
    saturated: AtomicBool,
}

#[cfg(test)]
impl DomainCounters {
    fn add(&self, counter: &AtomicU64, amount: u64) {
        if amount == 0 {
            return;
        }
        #[cfg(test)]
        TEST_COUNTER_RMWS.with(|operations| {
            operations.set(
                operations
                    .get()
                    .checked_add(1)
                    .expect("test counter-operation count remains bounded"),
            );
        });
        let previous = counter
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
                Some(current.saturating_add(amount))
            })
            .expect("saturating counter update always supplies a value");
        if previous.checked_add(amount).is_none() {
            self.saturated.store(true, Ordering::Relaxed);
        }
    }
}

/// Per-family lease totals in a VM manifest domain.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManifestKindCounts {
    /// Binary leases.
    pub binary: u64,
    /// Resource leases.
    pub resource: u64,
    /// Magic payload leases.
    pub magic: u64,
    /// Exact literal-generation leases.
    pub literal: u64,
    /// Ordinary External Pid, Port, and Ref identity leases.
    pub external_identity: u64,
    /// Immutable persistent-map Store leases.
    pub persistent_map: u64,
}

#[cfg(test)]
impl ManifestKindCounts {
    fn record(&mut self, kind: ExternalLeaseKind) {
        let slot = match kind {
            ExternalLeaseKind::Binary => &mut self.binary,
            ExternalLeaseKind::Resource => &mut self.resource,
            ExternalLeaseKind::Magic => &mut self.magic,
            ExternalLeaseKind::Literal => &mut self.literal,
            ExternalLeaseKind::ExternalIdentity => &mut self.external_identity,
            ExternalLeaseKind::PersistentMap => &mut self.persistent_map,
        };
        *slot = slot.saturating_add(1);
    }

    /// Return all owner and lease families combined.
    #[must_use]
    pub const fn total(self) -> u64 {
        self.binary
            .saturating_add(self.resource)
            .saturating_add(self.magic)
            .saturating_add(self.literal)
            .saturating_add(self.external_identity)
            .saturating_add(self.persistent_map)
    }

    fn checked_sub(self, released: Self) -> Option<Self> {
        Some(Self {
            binary: self.binary.checked_sub(released.binary)?,
            resource: self.resource.checked_sub(released.resource)?,
            magic: self.magic.checked_sub(released.magic)?,
            literal: self.literal.checked_sub(released.literal)?,
            external_identity: self
                .external_identity
                .checked_sub(released.external_identity)?,
            persistent_map: self.persistent_map.checked_sub(released.persistent_map)?,
        })
    }
}

/// Load-tolerant conservation snapshot for one VM manifest domain.
#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManifestConservation {
    /// Concrete lease carriers successfully acquired by builders.
    pub acquired: ManifestKindCounts,
    /// Concrete lease carriers released through ordinary `Drop`.
    pub released: ManifestKindCounts,
    /// Cumulative entries moved across typed authority boundaries.
    ///
    /// This is transition telemetry, not part of the conservation equation.
    /// An entry contributes when its builder seals.
    pub ownership_transitions: u64,
    /// Builders dropped or explicitly aborted before sealing.
    pub aborted_builders: u64,
    /// Sealed manifests explicitly retired.
    pub retired_manifests: u64,
    /// VM manifest owners that reached terminal teardown.
    pub vm_teardowns: u64,
    /// Whether any fixed-width telemetry counter saturated.
    ///
    /// Saturation makes aggregate conservation inconclusive. It never wraps a
    /// counter or changes typed carrier ownership.
    pub counters_saturated: bool,
}

#[cfg(test)]
impl ManifestConservation {
    /// Current acquired carriers not yet released.
    ///
    /// Per family, this states the conservation identity
    /// `acquired = released + outstanding`. `None` reports either an
    /// impossible release surplus or an inconclusive saturated snapshot.
    #[must_use]
    pub fn outstanding(self) -> Option<ManifestKindCounts> {
        if self.counters_saturated {
            return None;
        }
        self.acquired.checked_sub(self.released)
    }

    /// Whether each acquired family is either released or still outstanding.
    #[must_use]
    pub fn conserves(self) -> bool {
        self.outstanding().is_some()
    }

    /// Whether every acquired carrier reached ordinary typed `Drop`.
    #[must_use]
    pub fn is_fully_released(self) -> bool {
        !self.counters_saturated && self.acquired == self.released
    }
}

struct ManifestDomainState {
    vm: VmIdentityDomain,
    cursor: Mutex<GenerationCursor>,
    #[cfg(test)]
    counters: DomainCounters,
}

/// Cloneable identity handle for one VM's external-manifest protocol.
///
/// Cloning this handle retains only cold lifecycle identity. It is never stored
/// in or consulted by an ordinary direct process execution word.
#[derive(Clone)]
pub struct ExternalManifestDomain(Arc<ManifestDomainState>);

impl ExternalManifestDomain {
    fn mint_generation(&self) -> Result<ManifestGeneration, ManifestDomainError> {
        let mut cursor = self
            .0
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match *cursor {
            GenerationCursor::Running(next) => {
                *cursor = match next.get().checked_add(1).and_then(NonZeroU64::new) {
                    Some(next) => GenerationCursor::Running(next),
                    None => GenerationCursor::Exhausted,
                };
                Ok(ManifestGeneration(next))
            }
            GenerationCursor::Exhausted => Err(ManifestDomainError::GenerationExhausted),
            GenerationCursor::Terminal => Err(ManifestDomainError::Terminal),
        }
    }

    fn terminalize(&self) {
        let mut cursor = self
            .0
            .cursor
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *cursor = GenerationCursor::Terminal;
    }

    pub(crate) fn same_domain(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.0.vm.same_vm(vm)
    }

    #[cfg(test)]
    fn record_acquired(&self, kind: ExternalLeaseKind) {
        let counters = &self.0.counters;
        let counter = match kind {
            ExternalLeaseKind::Binary => &counters.acquired_binary,
            ExternalLeaseKind::Resource => &counters.acquired_resource,
            ExternalLeaseKind::Magic => &counters.acquired_magic,
            ExternalLeaseKind::Literal => &counters.acquired_literal,
            ExternalLeaseKind::ExternalIdentity => &counters.acquired_external_identity,
            ExternalLeaseKind::PersistentMap => &counters.acquired_persistent_map,
        };
        counters.add(counter, 1);
    }

    #[cfg(test)]
    fn record_released(&self, counts: ManifestKindCounts) {
        let counters = &self.0.counters;
        if counts.binary != 0 {
            counters.add(&counters.released_binary, counts.binary);
        }
        if counts.resource != 0 {
            counters.add(&counters.released_resource, counts.resource);
        }
        if counts.magic != 0 {
            counters.add(&counters.released_magic, counts.magic);
        }
        if counts.literal != 0 {
            counters.add(&counters.released_literal, counts.literal);
        }
        if counts.external_identity != 0 {
            counters.add(
                &counters.released_external_identity,
                counts.external_identity,
            );
        }
        if counts.persistent_map != 0 {
            counters.add(&counters.released_persistent_map, counts.persistent_map);
        }
    }

    #[cfg(test)]
    fn record_transition(&self, count: usize) {
        let counters = &self.0.counters;
        counters.add(&counters.ownership_transitions, count as u64);
    }

    /// Begin an unbounded manifest build in a fresh exact generation.
    pub fn begin_manifest<L>(&self) -> Result<ManifestBuilder<L>, ManifestDomainError> {
        self.begin_manifest_with_limit(u32::MAX)
    }

    /// Begin a manifest build with an explicit entry correctness bound.
    ///
    /// This is useful when a fragment builder already has a stricter input
    /// limit. Refusing the next entry returns its carrier to the caller.
    pub fn begin_manifest_with_limit<L>(
        &self,
        max_entries: u32,
    ) -> Result<ManifestBuilder<L>, ManifestDomainError> {
        self.begin_manifest_with_limit_in(max_entries, capture_allocator())
    }

    pub(crate) fn begin_manifest_in<L>(
        &self,
        allocator: OriginAllocator,
    ) -> Result<ManifestBuilder<L>, ManifestDomainError> {
        self.begin_manifest_with_limit_in(u32::MAX, allocator)
    }

    fn begin_manifest_with_limit_in<L>(
        &self,
        max_entries: u32,
        allocator: OriginAllocator,
    ) -> Result<ManifestBuilder<L>, ManifestDomainError> {
        let generation = self.mint_generation()?;
        Ok(ManifestBuilder {
            generation,
            max_entries,
            batch: Some(LeaseBatch::new(self.clone(), allocator)),
        })
    }

    #[cfg(test)]
    /// Snapshot fixed lifecycle counters for this protocol domain.
    #[must_use]
    pub fn conservation(&self) -> ManifestConservation {
        let counters = &self.0.counters;
        ManifestConservation {
            acquired: ManifestKindCounts {
                binary: counters.acquired_binary.load(Ordering::Relaxed),
                resource: counters.acquired_resource.load(Ordering::Relaxed),
                magic: counters.acquired_magic.load(Ordering::Relaxed),
                literal: counters.acquired_literal.load(Ordering::Relaxed),
                external_identity: counters.acquired_external_identity.load(Ordering::Relaxed),
                persistent_map: counters.acquired_persistent_map.load(Ordering::Relaxed),
            },
            released: ManifestKindCounts {
                binary: counters.released_binary.load(Ordering::Relaxed),
                resource: counters.released_resource.load(Ordering::Relaxed),
                magic: counters.released_magic.load(Ordering::Relaxed),
                literal: counters.released_literal.load(Ordering::Relaxed),
                external_identity: counters.released_external_identity.load(Ordering::Relaxed),
                persistent_map: counters.released_persistent_map.load(Ordering::Relaxed),
            },
            ownership_transitions: counters.ownership_transitions.load(Ordering::Relaxed),
            aborted_builders: counters.aborted_builders.load(Ordering::Relaxed),
            retired_manifests: counters.retired_manifests.load(Ordering::Relaxed),
            vm_teardowns: counters.vm_teardowns.load(Ordering::Relaxed),
            counters_saturated: counters.saturated.load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    fn with_next_generation(
        vm: VmIdentityDomain,
        next: NonZeroU64,
    ) -> (ExternalManifestVmOwner, Self) {
        let domain = Self(Arc::new(ManifestDomainState {
            vm,
            cursor: Mutex::new(GenerationCursor::Running(next)),
            counters: DomainCounters::default(),
        }));
        let owner = ExternalManifestVmOwner {
            domain: domain.clone(),
            terminalized: false,
        };
        (owner, domain)
    }
}

impl fmt::Debug for ExternalManifestDomain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ExternalManifestDomain(..)")
    }
}

/// Non-cloneable VM-lifetime authority for one manifest protocol domain.
///
/// Dropping this owner terminalizes generation minting. Existing manifests
/// manifests continue to own and release their carriers normally.
#[must_use = "dropping the VM owner terminalizes external-manifest admission"]
pub struct ExternalManifestVmOwner {
    domain: ExternalManifestDomain,
    terminalized: bool,
}

impl ExternalManifestVmOwner {
    /// Create one manifest protocol domain for an active VM identity.
    pub fn new(
        vm: VmIdentityDomain,
    ) -> Result<(Self, ExternalManifestDomain), ManifestDomainError> {
        if !vm.accepts_local_identity() {
            return Err(ManifestDomainError::Terminal);
        }
        let domain = ExternalManifestDomain(Arc::new(ManifestDomainState {
            vm,
            cursor: Mutex::new(GenerationCursor::Running(
                NonZeroU64::new(1).expect("one is nonzero"),
            )),
            #[cfg(test)]
            counters: DomainCounters::default(),
        }));
        Ok((
            Self {
                domain: domain.clone(),
                terminalized: false,
            },
            domain,
        ))
    }

    /// Terminalize manifest admission before dropping the owner.
    pub fn close(mut self) {
        self.terminalize();
    }

    fn terminalize(&mut self) {
        if self.terminalized {
            return;
        }
        self.domain.terminalize();
        #[cfg(test)]
        {
            let counters = &self.domain.0.counters;
            counters.add(&counters.vm_teardowns, 1);
        }
        self.terminalized = true;
    }
}

impl Drop for ExternalManifestVmOwner {
    fn drop(&mut self) {
        self.terminalize();
    }
}

impl fmt::Debug for ExternalManifestVmOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ExternalManifestVmOwner(..)")
    }
}

struct LeaseEntry<L> {
    id: ManifestLeaseId,
    metadata: ManifestLeaseMetadata,
    carrier: L,
}

struct LeaseBatch<L> {
    domain: ExternalManifestDomain,
    entries: ManifestVec<LeaseEntry<L>, OriginAllocator>,
}

impl<L> LeaseBatch<L> {
    fn new(domain: ExternalManifestDomain, allocator: OriginAllocator) -> Self {
        Self {
            domain,
            entries: ManifestVec::new_in(allocator),
        }
    }

    fn entries(&self) -> &[LeaseEntry<L>] {
        &self.entries
    }

    fn entries_mut(&mut self) -> &mut ManifestVec<LeaseEntry<L>, OriginAllocator> {
        &mut self.entries
    }

    fn retained_storage_report(&self) -> Option<ExternalManifestStorageReport> {
        let capacity = self.entries.capacity();
        let requested_bytes = capacity.checked_mul(std::mem::size_of::<LeaseEntry<L>>())?;
        Some(ExternalManifestStorageReport {
            requested_bytes: u64::try_from(requested_bytes).ok()?,
            requested_allocations: u64::from(capacity != 0),
        })
    }
}

#[cfg(test)]
impl<L> Drop for LeaseBatch<L> {
    fn drop(&mut self) {
        let entries = &self.entries;
        let mut released = ManifestKindCounts::default();
        for entry in entries {
            released.record(entry.metadata.kind());
        }
        self.domain.record_released(released);
        // Field drop now releases every concrete carrier exactly once.
    }
}

/// Reason one carrier could not enter a manifest builder.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestAcquireFailure {
    /// The builder's explicit entry bound was reached.
    EntryLimit,
    /// The entry vector could not reserve storage.
    Storage,
}

/// Failed manifest acquisition that returns the unconsumed carrier.
pub struct ManifestAcquireError<L> {
    reason: ManifestAcquireFailure,
    carrier: L,
}

impl<L> ManifestAcquireError<L> {
    /// Failure category.
    #[must_use]
    pub const fn reason(&self) -> ManifestAcquireFailure {
        self.reason
    }

    /// Recover the carrier that never entered manifest authority.
    #[must_use]
    pub fn into_carrier(self) -> L {
        self.carrier
    }
}

impl<L> fmt::Debug for ManifestAcquireError<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManifestAcquireError")
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Move-only manifest construction authority.
///
/// Dropping this value after any partial build aborts the build and releases
/// every acquired carrier by ordinary typed `Drop`.
#[must_use = "a manifest builder must be sealed or aborted"]
pub struct ManifestBuilder<L> {
    generation: ManifestGeneration,
    max_entries: u32,
    batch: Option<LeaseBatch<L>>,
}

impl<L> ManifestBuilder<L> {
    /// Exact generation minted for this build.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.generation
    }

    /// Number of carriers acquired so far.
    #[must_use]
    pub fn len(&self) -> usize {
        self.batch
            .as_ref()
            .expect("a live builder retains its batch")
            .entries()
            .len()
    }

    /// Whether no carrier has been acquired.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Acquire one concrete carrier into this builder.
    pub fn acquire(
        &mut self,
        metadata: ManifestLeaseMetadata,
        carrier: L,
    ) -> Result<ManifestLeaseId, ManifestAcquireError<L>> {
        let batch = self
            .batch
            .as_mut()
            .expect("a live builder retains its batch");
        if batch.entries().len() >= self.max_entries as usize {
            return Err(ManifestAcquireError {
                reason: ManifestAcquireFailure::EntryLimit,
                carrier,
            });
        }
        if batch.entries_mut().try_reserve(1).is_err() {
            return Err(ManifestAcquireError {
                reason: ManifestAcquireFailure::Storage,
                carrier,
            });
        }
        let Some(id) = ManifestLeaseId::from_index(batch.entries().len()) else {
            return Err(ManifestAcquireError {
                reason: ManifestAcquireFailure::EntryLimit,
                carrier,
            });
        };
        batch.entries_mut().push(LeaseEntry {
            id,
            metadata,
            carrier,
        });
        #[cfg(test)]
        batch.domain.record_acquired(metadata.kind());
        Ok(id)
    }

    /// Seal the complete build into unique manifest authority.
    pub fn seal(mut self) -> ExternalManifest<L> {
        let batch = self.batch.take().expect("a live builder retains its batch");
        #[cfg(test)]
        batch.domain.record_transition(batch.entries().len());
        ExternalManifest {
            generation: self.generation,
            batch,
        }
    }

    /// Abort this build and release every acquired carrier.
    pub fn abort(self) {
        drop(self);
    }
}

#[cfg(test)]
impl<L> Drop for ManifestBuilder<L> {
    fn drop(&mut self) {
        if let Some(batch) = self.batch.as_ref() {
            let counters = &batch.domain.0.counters;
            counters.add(&counters.aborted_builders, 1);
        }
    }
}

impl<L> fmt::Debug for ManifestBuilder<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManifestBuilder")
            .field("generation", &self.generation)
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

/// Borrowed view of one manifest carrier and its stable metadata.
pub struct ManifestLeaseRef<'a, L> {
    entry: &'a LeaseEntry<L>,
}

impl<'a, L> ManifestLeaseRef<'a, L> {
    /// Entry identity within its manifest generation.
    #[must_use]
    pub const fn id(&self) -> ManifestLeaseId {
        self.entry.id
    }

    /// Stable payload metadata.
    #[must_use]
    pub const fn metadata(&self) -> ManifestLeaseMetadata {
        self.entry.metadata
    }

    /// Borrow the concrete carrier without acquiring another owner.
    #[must_use]
    pub const fn carrier(&self) -> &'a L {
        &self.entry.carrier
    }
}

/// Move-only sealed manifest authority.
///
/// The type intentionally has no `Clone` implementation. Every state-changing
/// operation consumes it, so the compiler rejects duplicate authority:
///
/// ```compile_fail
/// use dreamvm_term::VmIdentityDomain;
/// use dreamvm_term::external_manifest::ExternalManifestVmOwner;
///
/// let (_vm, domain) =
///     ExternalManifestVmOwner::new(VmIdentityDomain::new()).unwrap();
/// let manifest = domain.begin_manifest::<()>().unwrap().seal();
/// let moved = manifest;
/// manifest.retire();
/// drop(moved);
/// ```
#[must_use = "a sealed manifest must transfer or retire"]
pub struct ExternalManifest<L> {
    generation: ManifestGeneration,
    batch: LeaseBatch<L>,
}

impl<L> ExternalManifest<L> {
    /// Exact manifest generation.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.generation
    }

    /// Number of concrete carriers owned by this authority.
    #[must_use]
    pub fn len(&self) -> usize {
        self.batch.entries().len()
    }

    /// Whether this authority owns no external carriers.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Borrow the VM manifest domain that owns this generation.
    #[must_use]
    pub const fn domain(&self) -> &ExternalManifestDomain {
        &self.batch.domain
    }

    /// Iterate concrete carriers without acquiring or releasing ownership.
    pub fn leases(&self) -> impl ExactSizeIterator<Item = ManifestLeaseRef<'_, L>> {
        self.batch
            .entries()
            .iter()
            .map(|entry| ManifestLeaseRef { entry })
    }

    pub(crate) fn lease(&self, id: ManifestLeaseId) -> Option<ManifestLeaseRef<'_, L>> {
        let index = usize::try_from(id.get().get().checked_sub(1)?).ok()?;
        self.batch
            .entries()
            .get(index)
            .filter(|entry| entry.id == id)
            .map(|entry| ManifestLeaseRef { entry })
    }

    pub(crate) fn retained_storage_report(&self) -> Option<ExternalManifestStorageReport> {
        self.batch.retained_storage_report()
    }

    /// Retire this owner and release all carriers through ordinary `Drop`.
    pub fn retire(self) {
        #[cfg(test)]
        {
            let counters = &self.batch.domain.0.counters;
            counters.add(&counters.retired_manifests, 1);
        }
        drop(self);
    }
}

impl<L> fmt::Debug for ExternalManifest<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternalManifest")
            .field("generation", &self.generation)
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    use super::*;
    use crate::binary_storage::BinaryStorage;
    use crate::{ErasedResource, MagicPayload, Ref, ResourceRef};

    #[derive(Clone, Default)]
    struct CarrierCounters {
        binary_drops: Arc<AtomicU64>,
        resource_drops: Arc<AtomicU64>,
        magic_drops: Arc<AtomicU64>,
        resource_force_closes: Arc<AtomicU64>,
    }

    impl CarrierCounters {
        fn binary_drops(&self) -> u64 {
            self.binary_drops.load(Ordering::Relaxed)
        }

        fn resource_drops(&self) -> u64 {
            self.resource_drops.load(Ordering::Relaxed)
        }

        fn magic_drops(&self) -> u64 {
            self.magic_drops.load(Ordering::Relaxed)
        }

        fn force_closes(&self) -> u64 {
            self.resource_force_closes.load(Ordering::Relaxed)
        }
    }

    struct CountedBinary {
        bytes: Vec<u8>,
        drops: Arc<AtomicU64>,
        reference: Ref,
    }

    impl crate::NativeResourceAllocationManifest for CountedBinary {
        fn reference(&self) -> &Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for CountedBinary {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn counted_binary_storage(bytes: Vec<u8>, drops: Arc<AtomicU64>) -> BinaryStorage {
        let allocation =
            crate::NativeResourceAllocationLease::from_manifest(Arc::new(CountedBinary {
                bytes,
                drops,
                reference: Ref::external(
                    erly_symbols::Ref::new(
                        erly_symbols::Atom::known("nonode@nohost"),
                        0,
                        &[91, 0, 0],
                    )
                    .expect("test reference"),
                ),
            }));
        let lease = crate::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<CountedBinary>()
                .expect("test native allocation")
                .bytes
        });
        BinaryStorage::native_resource(lease)
    }

    struct CountedResource {
        closed: AtomicBool,
        drops: Arc<AtomicU64>,
        force_closes: Arc<AtomicU64>,
    }

    impl ErasedResource for CountedResource {
        fn is_closed(&self) -> bool {
            self.closed.load(Ordering::Relaxed)
        }

        fn force_close(&self) {
            if !self.closed.swap(true, Ordering::Relaxed) {
                self.force_closes.fetch_add(1, Ordering::Relaxed);
            }
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl Drop for CountedResource {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    struct CountedMagic {
        drops: Arc<AtomicU64>,
    }

    impl Drop for CountedMagic {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::Relaxed);
        }
    }

    enum TermCarrier {
        Binary(BinaryStorage),
        Resource(ResourceRef),
        Magic(MagicPayload),
    }

    impl TermCarrier {
        fn binary(counters: &CarrierCounters) -> Self {
            Self::Binary(counted_binary_storage(
                b"retained binary".to_vec(),
                Arc::clone(&counters.binary_drops),
            ))
        }

        fn resource(counters: &CarrierCounters) -> Self {
            let resource: Arc<dyn ErasedResource> = Arc::new(CountedResource {
                closed: AtomicBool::new(false),
                drops: Arc::clone(&counters.resource_drops),
                force_closes: Arc::clone(&counters.resource_force_closes),
            });
            Self::Resource(ResourceRef::from_erased(resource, "CountedResource"))
        }

        fn magic(counters: &CarrierCounters) -> Self {
            Self::Magic(MagicPayload::new(Arc::new(CountedMagic {
                drops: Arc::clone(&counters.magic_drops),
            })))
        }
    }

    struct ExactOwnerProof {
        kind: ExternalLeaseKind,
        generation: u64,
        drops: Arc<AtomicU64>,
    }

    impl ExactOwnerProof {
        fn new(kind: ExternalLeaseKind, generation: u64) -> Self {
            Self {
                kind,
                generation,
                drops: Arc::new(AtomicU64::new(0)),
            }
        }

        fn metadata(&self, segment: u32) -> ManifestLeaseMetadata {
            metadata(self.kind, self.generation, segment)
        }

        fn carrier(&self, force_closes: &Arc<AtomicU64>) -> TermCarrier {
            match self.kind {
                ExternalLeaseKind::Binary => TermCarrier::Binary(counted_binary_storage(
                    vec![self.generation as u8],
                    Arc::clone(&self.drops),
                )),
                ExternalLeaseKind::Resource => {
                    let resource: Arc<dyn ErasedResource> = Arc::new(CountedResource {
                        closed: AtomicBool::new(false),
                        drops: Arc::clone(&self.drops),
                        force_closes: Arc::clone(force_closes),
                    });
                    TermCarrier::Resource(ResourceRef::from_erased(resource, "ExactOwnerProof"))
                }
                ExternalLeaseKind::Magic => {
                    TermCarrier::Magic(MagicPayload::new(Arc::new(CountedMagic {
                        drops: Arc::clone(&self.drops),
                    })))
                }
                ExternalLeaseKind::Literal
                | ExternalLeaseKind::ExternalIdentity
                | ExternalLeaseKind::PersistentMap => {
                    panic!("term-layer proof covers binary, resource, and magic")
                }
            }
        }

        fn assert_released_once(&self) {
            assert_eq!(
                self.drops.load(Ordering::Relaxed),
                1,
                "{:?} owner generation {} must release exactly once",
                self.kind,
                self.generation
            );
        }
    }

    fn owner_generation(value: u64) -> ExternalOwnerGeneration {
        ExternalOwnerGeneration::new(NonZeroU64::new(value).expect("generation is nonzero"))
    }

    fn metadata(kind: ExternalLeaseKind, generation: u64, segment: u32) -> ManifestLeaseMetadata {
        ManifestLeaseMetadata::new(
            kind,
            owner_generation(generation),
            ManifestSegment::new(segment),
        )
    }

    fn real_leases(counters: &CarrierCounters) -> Vec<(ManifestLeaseMetadata, TermCarrier)> {
        vec![
            (
                metadata(ExternalLeaseKind::Binary, 11, 1),
                TermCarrier::binary(counters),
            ),
            (
                metadata(ExternalLeaseKind::Resource, 22, 2),
                TermCarrier::resource(counters),
            ),
            (
                metadata(ExternalLeaseKind::Magic, 33, 1),
                TermCarrier::magic(counters),
            ),
        ]
    }

    fn build_manifest(
        domain: &ExternalManifestDomain,
        leases: Vec<(ManifestLeaseMetadata, TermCarrier)>,
    ) -> (ExternalManifest<TermCarrier>, Vec<ManifestLeaseId>) {
        let mut builder = domain.begin_manifest().expect("domain accepts a manifest");
        let ids = leases
            .into_iter()
            .map(|(metadata, carrier)| {
                builder
                    .acquire(metadata, carrier)
                    .expect("test manifest admits its carrier")
            })
            .collect();
        (builder.seal(), ids)
    }

    fn assert_triplet_conserved(domain: &ExternalManifestDomain) {
        let conservation = domain.conservation();
        assert!(conservation.conserves());
        assert!(conservation.is_fully_released());
        assert_eq!(conservation.acquired.binary, 1);
        assert_eq!(conservation.acquired.resource, 1);
        assert_eq!(conservation.acquired.magic, 1);
        assert_eq!(conservation.released, conservation.acquired);
        assert_eq!(
            conservation.outstanding(),
            Some(ManifestKindCounts::default())
        );
    }

    #[test]
    fn real_term_carriers_retire_once_without_forced_finalization() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (manifest, _) = build_manifest(&domain, real_leases(&counters));

        assert_eq!(manifest.len(), 3);
        assert!(manifest.domain().same_domain(&domain));
        for lease in manifest.leases() {
            match lease.carrier() {
                TermCarrier::Binary(storage) => assert_eq!(storage.as_slice(), b"retained binary"),
                TermCarrier::Resource(resource) => {
                    assert_eq!(resource.type_name(), "CountedResource");
                    assert!(!resource.is_closed());
                }
                TermCarrier::Magic(payload) => {
                    assert!(payload.downcast_ref::<CountedMagic>().is_some())
                }
            }
        }
        assert_eq!(counters.binary_drops(), 0);
        assert_eq!(counters.resource_drops(), 0);
        assert_eq!(counters.magic_drops(), 0);
        manifest.retire();

        assert_triplet_conserved(&domain);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn bounded_exact_generation_proof_releases_each_real_owner_once() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let force_closes = Arc::new(AtomicU64::new(0));
        let proofs = [
            ExactOwnerProof::new(ExternalLeaseKind::Binary, 101),
            ExactOwnerProof::new(ExternalLeaseKind::Binary, 102),
            ExactOwnerProof::new(ExternalLeaseKind::Resource, 201),
            ExactOwnerProof::new(ExternalLeaseKind::Resource, 202),
            ExactOwnerProof::new(ExternalLeaseKind::Magic, 301),
            ExactOwnerProof::new(ExternalLeaseKind::Magic, 302),
        ];
        let leases = proofs
            .iter()
            .enumerate()
            .map(|(segment, proof)| (proof.metadata(segment as u32), proof.carrier(&force_closes)))
            .collect();
        let (manifest, _) = build_manifest(&domain, leases);

        manifest.retire();

        let conservation = domain.conservation();
        assert_eq!(conservation.acquired.binary, 2);
        assert_eq!(conservation.acquired.resource, 2);
        assert_eq!(conservation.acquired.magic, 2);
        assert!(conservation.is_fully_released());
        for proof in &proofs {
            proof.assert_released_once();
        }
        assert_eq!(force_closes.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn partial_build_failure_and_unwind_abort_typed_carriers() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();

        let mut bounded = domain
            .begin_manifest_with_limit(1)
            .expect("domain accepts bounded build");
        bounded
            .acquire(
                metadata(ExternalLeaseKind::Binary, 1, 0),
                TermCarrier::binary(&counters),
            )
            .expect("first carrier fits");
        let refused = bounded
            .acquire(
                metadata(ExternalLeaseKind::Resource, 2, 0),
                TermCarrier::resource(&counters),
            )
            .expect_err("second carrier exceeds the explicit bound");
        assert_eq!(refused.reason(), ManifestAcquireFailure::EntryLimit);
        drop(refused.into_carrier());
        bounded.abort();

        let unwind = catch_unwind(AssertUnwindSafe(|| {
            let mut builder = domain
                .begin_manifest()
                .expect("domain accepts panic-path build");
            builder
                .acquire(
                    metadata(ExternalLeaseKind::Magic, 3, 0),
                    TermCarrier::magic(&counters),
                )
                .expect("magic carrier enters panic-path build");
            panic!("simulate fragment build panic");
        }));
        assert!(unwind.is_err());

        let conservation = domain.conservation();
        assert_eq!(conservation.aborted_builders, 2);
        assert_eq!(conservation.acquired.binary, 1);
        assert_eq!(conservation.acquired.resource, 0);
        assert_eq!(conservation.acquired.magic, 1);
        assert_eq!(conservation.released.binary, 1);
        assert_eq!(conservation.released.magic, 1);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn test_counter_storage_and_live_manifest_metadata_are_exact() {
        assert_eq!(
            std::mem::size_of::<DomainCounters>(),
            16 * std::mem::size_of::<AtomicU64>() + 8
        );
        assert_eq!(
            std::mem::size_of::<ExternalManifestDomain>(),
            std::mem::size_of::<Arc<ManifestDomainState>>()
        );
        assert_eq!(std::mem::size_of::<ManifestLeaseMetadata>(), 16);
        assert_eq!(std::mem::size_of::<LeaseEntry<()>>(), 24);
        assert_eq!(
            std::mem::size_of::<Option<ExternalManifest<()>>>(),
            std::mem::size_of::<ExternalManifest<()>>()
        );
    }

    #[test]
    fn empty_lifecycle_paths_issue_no_counter_rmw() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        TEST_COUNTER_RMWS.with(|operations| operations.set(0));

        let manifest = domain
            .begin_manifest::<TermCarrier>()
            .expect("domain accepts empty manifest")
            .seal();
        assert_eq!(TEST_COUNTER_RMWS.with(std::cell::Cell::get), 0);
        manifest.retire();
        assert_eq!(TEST_COUNTER_RMWS.with(std::cell::Cell::get), 1);
    }

    #[test]
    fn saturated_telemetry_is_inconclusive_and_never_wraps() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = &domain.0.counters;
        counters.add(&counters.acquired_binary, u64::MAX);
        counters.add(&counters.acquired_binary, 1);

        let conservation = domain.conservation();
        assert_eq!(conservation.acquired.binary, u64::MAX);
        assert!(conservation.counters_saturated);
        assert_eq!(conservation.outstanding(), None);
        assert!(!conservation.conserves());
        assert!(!conservation.is_fully_released());
    }

    #[test]
    fn process_close_and_vm_teardown_release_with_terminal_admission() {
        let (vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (manifest, _) = build_manifest(&domain, real_leases(&counters));

        drop(vm_owner);
        assert!(matches!(
            domain.begin_manifest::<TermCarrier>(),
            Err(ManifestDomainError::Terminal)
        ));
        assert_eq!(domain.conservation().vm_teardowns, 1);
        assert_eq!(
            domain
                .conservation()
                .outstanding()
                .map(ManifestKindCounts::total),
            Some(3)
        );

        manifest.retire();
        assert_triplet_conserved(&domain);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn generation_exhaustion_is_terminal_without_replacement() {
        let (vm_owner, domain) =
            ExternalManifestDomain::with_next_generation(VmIdentityDomain::new(), NonZeroU64::MAX);
        let last = domain
            .begin_manifest::<TermCarrier>()
            .expect("maximum generation is issued once")
            .seal();
        assert_eq!(last.generation().get(), NonZeroU64::MAX);
        assert!(matches!(
            domain.begin_manifest::<TermCarrier>(),
            Err(ManifestDomainError::GenerationExhausted)
        ));
        last.retire();
        vm_owner.close();
    }
}
