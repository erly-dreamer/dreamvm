//! Consuming ownership for external payload manifests and attachment slots.
//!
//! This module is the owner-agnostic lifetime nucleus for the selected
//! non-owning execution word. It owns neither process heaps nor root-scanning
//! policy. Higher layers provide concrete lease carriers, perform complete
//! stopped-process scans, and pair this attachment-table authority with their
//! storage descriptors.
//!
//! Carriers are released only by ordinary Rust [`Drop`]. The protocol never
//! invokes a force-close hook, finalizer callback, or dynamically dispatched
//! release operation. It is generic over the carrier type, so concrete binary,
//! resource, magic, literal-generation, and legacy adapters stay in their
//! owning crates.
//!
//! This nucleus sits below the fragment lifecycle state machine. In
//! particular, it does not decide whether a fragment is `Unique`, `Shared`,
//! or `AttachedShared`. A higher-layer owner must hide this table and expose
//! partition operations only while it holds its irreversible unique-state
//! capability. The `Attached` location below describes carrier location, not
//! fragment sharing policy.
//!
//! Production telemetry is fixed-size cold-path state: twenty-four `AtomicU64`
//! fields plus a saturation flag (200 bytes on the supported 64-bit target)
//! per protocol domain. Acquisition, release, and owner transitions use
//! relaxed atomics only at manifest lifecycle boundaries. Ordinary direct
//! process-word projection performs no manifest lookup and no telemetry
//! traffic.
//!
//! Concrete carrier destructors must not unwind. Ordinary `Arc`-backed binary,
//! resource, magic, and literal carriers satisfy that Rust ownership
//! invariant. The protocol remains unwind-safe when surrounding construction
//! or transfer code panics, but it cannot promise completion telemetry after a
//! carrier violates the destructor invariant or a double panic aborts the
//! process.

use allocator_api2::vec::Vec as ManifestVec;
use dreamvm_alloc::{OriginAllocator, capture_allocator};
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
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
    /// A detached legacy owner retained during family migration.
    DetachedLegacy,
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

/// Nonzero generation of one manifest or attachment table.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ManifestGeneration(NonZeroU64);

impl ManifestGeneration {
    /// Return the nonzero generation.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Current location of manifest carrier authority.
///
/// This is deliberately not the higher-layer fragment share state. Segment
/// adoption and graph integration require a separate unique-state capability
/// from the fragment owner that embeds this nucleus.
#[derive(Debug, PartialEq, Eq)]
pub enum ManifestAuthorityLocation {
    /// A sealed carrier owner that has not entered an attachment table.
    Standalone,
    /// Carrier authority held by one attachment-table slot.
    Attached,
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

#[derive(Default)]
struct DomainCounters {
    acquired_binary: AtomicU64,
    acquired_resource: AtomicU64,
    acquired_magic: AtomicU64,
    acquired_literal: AtomicU64,
    acquired_external_identity: AtomicU64,
    acquired_persistent_map: AtomicU64,
    acquired_legacy: AtomicU64,
    released_binary: AtomicU64,
    released_resource: AtomicU64,
    released_magic: AtomicU64,
    released_literal: AtomicU64,
    released_external_identity: AtomicU64,
    released_persistent_map: AtomicU64,
    released_legacy: AtomicU64,
    ownership_transitions: AtomicU64,
    aborted_builders: AtomicU64,
    retired_manifests: AtomicU64,
    cross_vm_rejections: AtomicU64,
    destination_reacquisitions: AtomicU64,
    attachment_replacements: AtomicU64,
    segment_adoptions: AtomicU64,
    integrations: AtomicU64,
    attachment_table_closes: AtomicU64,
    vm_teardowns: AtomicU64,
    saturated: AtomicBool,
}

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
    /// Detached legacy leases.
    pub detached_legacy: u64,
}

impl ManifestKindCounts {
    fn record(&mut self, kind: ExternalLeaseKind) {
        let slot = match kind {
            ExternalLeaseKind::Binary => &mut self.binary,
            ExternalLeaseKind::Resource => &mut self.resource,
            ExternalLeaseKind::Magic => &mut self.magic,
            ExternalLeaseKind::Literal => &mut self.literal,
            ExternalLeaseKind::ExternalIdentity => &mut self.external_identity,
            ExternalLeaseKind::PersistentMap => &mut self.persistent_map,
            ExternalLeaseKind::DetachedLegacy => &mut self.detached_legacy,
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
            .saturating_add(self.detached_legacy)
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
            detached_legacy: self.detached_legacy.checked_sub(released.detached_legacy)?,
        })
    }
}

/// Load-tolerant conservation snapshot for one VM manifest domain.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ManifestConservation {
    /// Concrete lease carriers successfully acquired by builders.
    pub acquired: ManifestKindCounts,
    /// Concrete lease carriers released through ordinary `Drop`.
    pub released: ManifestKindCounts,
    /// Cumulative entries moved across typed authority boundaries.
    ///
    /// This is transition telemetry, not part of the conservation equation.
    /// One entry may contribute at seal, attach, and partition boundaries.
    pub ownership_transitions: u64,
    /// Builders dropped or explicitly aborted before sealing.
    pub aborted_builders: u64,
    /// Sealed manifests explicitly retired outside table teardown.
    pub retired_manifests: u64,
    /// Direct attachments rejected across VM or protocol-domain boundaries.
    pub cross_vm_rejections: u64,
    /// Manifests rebuilt through an explicit destination factory.
    pub destination_reacquisitions: u64,
    /// Quiescent table-slot replacements completed.
    pub attachment_replacements: u64,
    /// Segment-adoption partitions completed.
    pub segment_adoptions: u64,
    /// Live-graph integration partitions completed.
    pub integrations: u64,
    /// Attachment tables closed explicitly or by owner drop.
    pub attachment_table_closes: u64,
    /// VM manifest owners that reached terminal teardown.
    pub vm_teardowns: u64,
    /// Whether any fixed-width telemetry counter saturated.
    ///
    /// Saturation makes aggregate conservation inconclusive. It never wraps a
    /// counter or changes typed carrier ownership.
    pub counters_saturated: bool,
}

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

    fn same_vm(&self, other: &Self) -> bool {
        self.0.vm.same_vm(&other.0.vm)
    }

    pub(crate) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.0.vm.same_vm(vm)
    }

    fn record_acquired(&self, kind: ExternalLeaseKind) {
        let counters = &self.0.counters;
        let counter = match kind {
            ExternalLeaseKind::Binary => &counters.acquired_binary,
            ExternalLeaseKind::Resource => &counters.acquired_resource,
            ExternalLeaseKind::Magic => &counters.acquired_magic,
            ExternalLeaseKind::Literal => &counters.acquired_literal,
            ExternalLeaseKind::ExternalIdentity => &counters.acquired_external_identity,
            ExternalLeaseKind::PersistentMap => &counters.acquired_persistent_map,
            ExternalLeaseKind::DetachedLegacy => &counters.acquired_legacy,
        };
        counters.add(counter, 1);
    }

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
        if counts.detached_legacy != 0 {
            counters.add(&counters.released_legacy, counts.detached_legacy);
        }
    }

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

    /// Open an empty attachment-table nucleus at epoch one.
    pub fn open_attachment_table<L>(
        &self,
    ) -> Result<ExternalAttachmentTable<L>, ManifestDomainError> {
        Ok(ExternalAttachmentTable {
            domain: self.clone(),
            generation: self.mint_generation()?,
            epoch: NonZeroU64::new(1).expect("one is nonzero"),
            replacement_terminal: false,
            slots: Vec::new(),
            close_recorded: false,
        })
    }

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
                detached_legacy: counters.acquired_legacy.load(Ordering::Relaxed),
            },
            released: ManifestKindCounts {
                binary: counters.released_binary.load(Ordering::Relaxed),
                resource: counters.released_resource.load(Ordering::Relaxed),
                magic: counters.released_magic.load(Ordering::Relaxed),
                literal: counters.released_literal.load(Ordering::Relaxed),
                external_identity: counters.released_external_identity.load(Ordering::Relaxed),
                persistent_map: counters.released_persistent_map.load(Ordering::Relaxed),
                detached_legacy: counters.released_legacy.load(Ordering::Relaxed),
            },
            ownership_transitions: counters.ownership_transitions.load(Ordering::Relaxed),
            aborted_builders: counters.aborted_builders.load(Ordering::Relaxed),
            retired_manifests: counters.retired_manifests.load(Ordering::Relaxed),
            cross_vm_rejections: counters.cross_vm_rejections.load(Ordering::Relaxed),
            destination_reacquisitions: counters.destination_reacquisitions.load(Ordering::Relaxed),
            attachment_replacements: counters.attachment_replacements.load(Ordering::Relaxed),
            segment_adoptions: counters.segment_adoptions.load(Ordering::Relaxed),
            integrations: counters.integrations.load(Ordering::Relaxed),
            attachment_table_closes: counters.attachment_table_closes.load(Ordering::Relaxed),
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
/// and attachment tables continue to own and release their carriers normally.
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
        let counters = &self.domain.0.counters;
        counters.add(&counters.vm_teardowns, 1);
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
    entries: Option<ManifestVec<LeaseEntry<L>, OriginAllocator>>,
}

impl<L> LeaseBatch<L> {
    fn new(domain: ExternalManifestDomain, allocator: OriginAllocator) -> Self {
        Self {
            domain,
            entries: Some(ManifestVec::new_in(allocator)),
        }
    }

    fn from_entries(
        domain: ExternalManifestDomain,
        entries: ManifestVec<LeaseEntry<L>, OriginAllocator>,
    ) -> Self {
        Self {
            domain,
            entries: Some(entries),
        }
    }

    fn entries(&self) -> &[LeaseEntry<L>] {
        self.entries
            .as_deref()
            .expect("a live lease batch retains its entries")
    }

    fn entries_mut(&mut self) -> &mut ManifestVec<LeaseEntry<L>, OriginAllocator> {
        self.entries
            .as_mut()
            .expect("a live lease batch retains its entries")
    }

    fn retained_storage_report(&self) -> Option<ExternalManifestStorageReport> {
        let capacity = self
            .entries
            .as_ref()
            .expect("a live lease batch retains its entries")
            .capacity();
        let requested_bytes = capacity.checked_mul(std::mem::size_of::<LeaseEntry<L>>())?;
        Some(ExternalManifestStorageReport {
            requested_bytes: u64::try_from(requested_bytes).ok()?,
            requested_allocations: u64::from(capacity != 0),
        })
    }

    fn into_parts(
        mut self,
    ) -> (
        ExternalManifestDomain,
        ManifestVec<LeaseEntry<L>, OriginAllocator>,
    ) {
        let domain = self.domain.clone();
        let entries = self
            .entries
            .take()
            .expect("a consumed lease batch retains its entries");
        (domain, entries)
    }
}

impl<L> Drop for LeaseBatch<L> {
    fn drop(&mut self) {
        let Some(entries) = self.entries.as_ref() else {
            return;
        };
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
        batch.domain.record_acquired(metadata.kind());
        Ok(id)
    }

    /// Seal the complete build into unique manifest authority.
    pub fn seal(mut self) -> ExternalManifest<L> {
        let batch = self.batch.take().expect("a live builder retains its batch");
        batch.domain.record_transition(batch.entries().len());
        ExternalManifest {
            generation: self.generation,
            location: ManifestAuthorityLocation::Standalone,
            batch,
        }
    }

    /// Abort this build and release every acquired carrier.
    pub fn abort(self) {
        drop(self);
    }
}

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

/// Explicit destination carrier returned by a reacquisition factory.
pub struct ReacquiredManifestLease<L> {
    metadata: ManifestLeaseMetadata,
    carrier: L,
}

impl<L> ReacquiredManifestLease<L> {
    /// Pair destination metadata with the newly acquired concrete carrier.
    #[must_use]
    pub const fn new(metadata: ManifestLeaseMetadata, carrier: L) -> Self {
        Self { metadata, carrier }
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
    location: ManifestAuthorityLocation,
    batch: LeaseBatch<L>,
}

impl<L> ExternalManifest<L> {
    /// Exact manifest generation.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.generation
    }

    /// Current location of the consuming carrier authority.
    #[must_use]
    pub const fn location(&self) -> &ManifestAuthorityLocation {
        &self.location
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

    /// Partition this owner through one complete, duplicate-free plan.
    ///
    /// Kept entries physically move to the returned manifest. Released entries
    /// drop before return. An invalid plan returns this owner unchanged.
    pub fn partition(
        self,
        plan: ManifestPartitionPlan,
    ) -> Result<ManifestPartition<L>, ManifestPlanFailure<L>> {
        let prepared = match plan.prepare(&self) {
            Ok(prepared) => prepared,
            Err(error) => {
                return Err(ManifestPlanFailure {
                    manifest: self,
                    error,
                });
            }
        };
        let location = match &self.location {
            ManifestAuthorityLocation::Standalone => ManifestAuthorityLocation::Standalone,
            ManifestAuthorityLocation::Attached => ManifestAuthorityLocation::Attached,
        };
        match self.partition_prepared(prepared, location) {
            Ok(partition) => Ok(partition),
            Err((manifest, error)) => Err(ManifestPlanFailure { manifest, error }),
        }
    }

    fn partition_prepared(
        self,
        prepared: PreparedPartitionPlan,
        next_location: ManifestAuthorityLocation,
    ) -> Result<ManifestPartition<L>, (Self, ManifestPlanError)> {
        let kept_count = prepared
            .entries
            .iter()
            .filter(|entry| entry.disposition == ManifestDisposition::Keep)
            .count();
        let released_count = prepared.entries.len() - kept_count;
        let allocator = self
            .batch
            .entries
            .as_ref()
            .expect("live batch retains entries")
            .allocator()
            .clone();
        let mut kept = ManifestVec::new_in(allocator.clone());
        let mut released = ManifestVec::new_in(allocator);
        if kept.try_reserve_exact(kept_count).is_err()
            || released.try_reserve_exact(released_count).is_err()
        {
            return Err((self, ManifestPlanError::Storage));
        }

        let generation = self.generation;
        let (domain, entries) = self.batch.into_parts();
        for (entry, decision) in entries.into_iter().zip(prepared.entries) {
            debug_assert_eq!(entry.id, decision.id);
            match decision.disposition {
                ManifestDisposition::Keep => kept.push(entry),
                ManifestDisposition::Release => released.push(entry),
            }
        }
        let kept = LeaseBatch::from_entries(domain.clone(), kept);
        let released = LeaseBatch::from_entries(domain, released);
        kept.domain.record_transition(kept.entries().len());
        // Both partitions are tracked batches before the dead side drops. If
        // surrounding code unwinds, the kept side therefore records and drops
        // its carriers through the same path.
        drop(released);
        Ok(ManifestPartition {
            retained: ExternalManifest {
                generation,
                location: next_location,
                batch: kept,
            },
            released: released_count,
        })
    }

    /// Reacquire every carrier explicitly for `destination`.
    ///
    /// The factory borrows each source carrier and must return a distinct
    /// destination carrier plus its destination metadata. No `Clone` bound is
    /// inferred. On factory or storage failure, every partial destination
    /// carrier drops and the intact source authority is returned for retry.
    pub fn reacquire_for<M, E, F>(
        self,
        destination: &ExternalManifestDomain,
        mut factory: F,
    ) -> Result<ExternalManifest<M>, ManifestReacquireError<L, E>>
    where
        F: FnMut(
            &ExternalManifestDomain,
            ManifestLeaseRef<'_, L>,
        ) -> Result<ReacquiredManifestLease<M>, E>,
    {
        let limit = u32::try_from(self.len()).unwrap_or(u32::MAX);
        let mut builder = match destination.begin_manifest_with_limit(limit) {
            Ok(builder) => builder,
            Err(error) => {
                return Err(ManifestReacquireError {
                    source: self,
                    reason: ManifestReacquireFailure::Destination(error),
                });
            }
        };
        let build_result = (|| {
            for lease in self.leases() {
                let destination_lease =
                    factory(self.domain(), lease).map_err(ManifestReacquireFailure::Factory)?;
                if let Err(error) =
                    builder.acquire(destination_lease.metadata, destination_lease.carrier)
                {
                    drop(error.into_carrier());
                    return Err(ManifestReacquireFailure::Storage);
                }
            }
            Ok(())
        })();
        if let Err(reason) = build_result {
            return Err(ManifestReacquireError {
                source: self,
                reason,
            });
        }
        let destination_manifest = builder.seal();
        let counters = &destination.0.counters;
        counters.add(&counters.destination_reacquisitions, self.len() as u64);
        drop(self);
        Ok(destination_manifest)
    }

    /// Retire this owner and release all carriers through ordinary `Drop`.
    pub fn retire(self) {
        let counters = &self.batch.domain.0.counters;
        counters.add(&counters.retired_manifests, 1);
        drop(self);
    }
}

impl<L> fmt::Debug for ExternalManifest<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternalManifest")
            .field("generation", &self.generation)
            .field("location", &self.location)
            .field("entries", &self.len())
            .finish_non_exhaustive()
    }
}

/// Successful partition result.
pub struct ManifestPartition<L> {
    retained: ExternalManifest<L>,
    released: usize,
}

impl<L> ManifestPartition<L> {
    /// Consume the result into the retained manifest.
    pub fn into_retained(self) -> ExternalManifest<L> {
        self.retained
    }

    /// Entries released during the partition.
    #[must_use]
    pub const fn released(&self) -> usize {
        self.released
    }
}

impl<L> fmt::Debug for ManifestPartition<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManifestPartition")
            .field("retained", &self.retained)
            .field("released", &self.released)
            .finish()
    }
}

/// Why explicit destination reacquisition failed.
pub enum ManifestReacquireFailure<E> {
    /// The destination domain could not mint a manifest generation.
    Destination(ManifestDomainError),
    /// The concrete adapter refused one destination carrier.
    Factory(E),
    /// Destination manifest storage could not admit a carrier.
    Storage,
}

/// Failed destination reacquisition with intact source authority.
pub struct ManifestReacquireError<L, E> {
    source: ExternalManifest<L>,
    reason: ManifestReacquireFailure<E>,
}

impl<L, E> ManifestReacquireError<L, E> {
    /// Recover the intact source manifest and failure reason.
    pub fn into_parts(self) -> (ExternalManifest<L>, ManifestReacquireFailure<E>) {
        (self.source, self.reason)
    }
}

/// Fate assigned to one manifest entry by a complete partition plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestDisposition {
    /// Move this entry into the retained authority.
    Keep,
    /// Release this entry with the dead remainder.
    Release,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PartitionDecision {
    id: ManifestLeaseId,
    disposition: ManifestDisposition,
}

/// Complete entry-by-entry plan for one exact manifest generation.
///
/// Construction permits arbitrary input order so callers can append decisions
/// during a root walk. Application rejects missing, duplicate, foreign, and
/// wrong-generation entries before moving any carrier.
#[derive(Debug)]
pub struct ManifestPartitionPlan {
    generation: ManifestGeneration,
    entries: Vec<PartitionDecision>,
}

impl ManifestPartitionPlan {
    /// Begin a plan for one exact manifest generation.
    #[must_use]
    pub const fn new(generation: ManifestGeneration) -> Self {
        Self {
            generation,
            entries: Vec::new(),
        }
    }

    /// Append one entry decision without infallible allocation.
    pub fn push(
        &mut self,
        id: ManifestLeaseId,
        disposition: ManifestDisposition,
    ) -> Result<(), ManifestPlanError> {
        self.entries
            .try_reserve(1)
            .map_err(|_| ManifestPlanError::Storage)?;
        self.entries.push(PartitionDecision { id, disposition });
        Ok(())
    }

    fn prepare<L>(
        mut self,
        manifest: &ExternalManifest<L>,
    ) -> Result<PreparedPartitionPlan, ManifestPlanError> {
        if self.generation != manifest.generation {
            return Err(ManifestPlanError::WrongGeneration {
                expected: manifest.generation,
                actual: self.generation,
            });
        }
        let expected = manifest.len();
        if self.entries.len() != expected {
            return Err(ManifestPlanError::Incomplete {
                expected,
                actual: self.entries.len(),
            });
        }
        self.entries.sort_unstable_by_key(|entry| entry.id);
        for pair in self.entries.windows(2) {
            if pair[0].id == pair[1].id {
                return Err(ManifestPlanError::Duplicate(pair[0].id));
            }
        }
        for (decision, entry) in self.entries.iter().zip(manifest.batch.entries()) {
            if decision.id != entry.id {
                return Err(ManifestPlanError::Unknown(decision.id));
            }
        }
        Ok(PreparedPartitionPlan {
            entries: self.entries,
        })
    }
}

struct PreparedPartitionPlan {
    entries: Vec<PartitionDecision>,
}

/// Invalid or unallocatable partition plan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestPlanError {
    /// The plan names another manifest generation.
    WrongGeneration {
        /// Generation owned by the manifest.
        expected: ManifestGeneration,
        /// Generation named by the plan.
        actual: ManifestGeneration,
    },
    /// The plan does not classify every manifest entry exactly once.
    Incomplete {
        /// Required entry count.
        expected: usize,
        /// Supplied entry count.
        actual: usize,
    },
    /// One entry appears more than once.
    Duplicate(ManifestLeaseId),
    /// An entry does not belong to this manifest.
    Unknown(ManifestLeaseId),
    /// Segment adoption classified an entry contrary to its segment.
    SegmentMismatch(ManifestLeaseId),
    /// Temporary partition storage could not be reserved.
    Storage,
}

/// Failed partition that returns the unchanged manifest authority.
pub struct ManifestPlanFailure<L> {
    manifest: ExternalManifest<L>,
    error: ManifestPlanError,
}

impl<L> ManifestPlanFailure<L> {
    /// Recover the unchanged manifest and validation failure.
    pub fn into_parts(self) -> (ExternalManifest<L>, ManifestPlanError) {
        (self.manifest, self.error)
    }
}

impl<L> fmt::Debug for ManifestPlanFailure<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ManifestPlanFailure")
            .field("manifest", &self.manifest)
            .field("error", &self.error)
            .finish()
    }
}

/// Nonzero one-based attachment slot encoded by an external execution word.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ExternalOwnerSlot(NonZeroU32);

impl ExternalOwnerSlot {
    fn from_index(index: usize) -> Option<Self> {
        let one_based = u32::try_from(index.checked_add(1)?).ok()?;
        if one_based > MAX_EXTERNAL_OWNER_SLOT {
            return None;
        }
        NonZeroU32::new(one_based).map(Self)
    }

    fn index(self) -> usize {
        (self.0.get() - 1) as usize
    }

    /// Return the one-based slot encoded in the execution word.
    #[must_use]
    pub const fn get(self) -> NonZeroU32 {
        self.0
    }
}

/// Epoch ticket captured by one stopped process access scope.
///
/// Tickets may be cloned once per scope, but no owner state is cloneable.
#[derive(Clone)]
pub struct AttachmentAccessTicket {
    domain: ExternalManifestDomain,
    table_generation: ManifestGeneration,
    epoch: NonZeroU64,
}

impl AttachmentAccessTicket {
    /// Global nonzero attachment-table epoch.
    #[must_use]
    pub const fn epoch(&self) -> NonZeroU64 {
        self.epoch
    }

    /// Exact attachment-table generation.
    #[must_use]
    pub const fn table_generation(&self) -> ManifestGeneration {
        self.table_generation
    }
}

impl fmt::Debug for AttachmentAccessTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AttachmentAccessTicket")
            .field("table_generation", &self.table_generation)
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// Read-only view of one attached manifest.
pub struct AttachedManifestRef<'a, L> {
    slot: ExternalOwnerSlot,
    manifest: &'a ExternalManifest<L>,
}

impl<'a, L> AttachedManifestRef<'a, L> {
    /// Slot selected by an external execution word.
    #[must_use]
    pub const fn slot(&self) -> ExternalOwnerSlot {
        self.slot
    }

    /// Exact manifest generation in this slot.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.manifest.generation
    }

    /// Current location of the attached carrier authority.
    #[must_use]
    pub const fn location(&self) -> &ManifestAuthorityLocation {
        &self.manifest.location
    }

    /// Iterate the slot's concrete lease metadata and carriers.
    pub fn leases(&self) -> impl ExactSizeIterator<Item = ManifestLeaseRef<'_, L>> {
        self.manifest.leases()
    }
}

/// Attachment-table or quiescence validation failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentError {
    /// A ticket or proof belongs to another VM protocol domain.
    ForeignDomain,
    /// A ticket or proof belongs to another attachment table.
    ForeignTable,
    /// A ticket or proof names an earlier global epoch.
    StaleEpoch {
        /// Table's current epoch.
        expected: NonZeroU64,
        /// Epoch supplied by the ticket or proof.
        actual: NonZeroU64,
    },
    /// An owner slot is outside the table.
    MissingSlot(ExternalOwnerSlot),
    /// A word-edge scan reached a vacant slot.
    VacantSlot(ExternalOwnerSlot),
    /// A replacement expected a vacant slot but found an owner.
    OccupiedSlot(ExternalOwnerSlot),
    /// The 28-bit owner-slot space is exhausted.
    SlotExhausted,
    /// The stopped scan found live execution-word edges to this slot.
    SlotStillLive {
        /// Slot that cannot be replaced.
        slot: ExternalOwnerSlot,
        /// Edges recorded by the completed stopped scan.
        edges: u64,
    },
    /// Scan edge accounting overflowed.
    LiveEdgeOverflow(ExternalOwnerSlot),
    /// Epoch `u64::MAX` terminalized all later slot replacement.
    EpochExhausted,
    /// Replacement was already terminal after epoch exhaustion.
    ReplacementTerminal,
    /// A partition plan was invalid.
    Plan(ManifestPlanError),
}

/// Rejected attachment operation that returns the manifest carrier.
pub struct AttachmentCarrierError<L> {
    manifest: ExternalManifest<L>,
    error: AttachmentError,
}

impl<L> AttachmentCarrierError<L> {
    /// Recover the unchanged manifest and validation failure.
    pub fn into_parts(self) -> (ExternalManifest<L>, AttachmentError) {
        (self.manifest, self.error)
    }
}

/// Stopped-process scan of external owner-slot edges.
///
/// The table counts only edges reported by the higher root authority during a
/// bounded stopped scan. This is not a per-word runtime refcount. Calling
/// [`Self::complete`] asserts that the higher layer visited its complete root
/// and mutable-interior inventory; this layer deliberately does not own that
/// inventory or its policy.
#[must_use = "a stopped attachment scan must be completed or discarded"]
pub struct AttachmentScan {
    ticket: AttachmentAccessTicket,
    occupied: Vec<bool>,
    live_edges: Vec<u64>,
}

impl AttachmentScan {
    /// Record one live execution-word edge found by the stopped scan.
    pub fn record_live_edge(&mut self, slot: ExternalOwnerSlot) -> Result<(), AttachmentError> {
        let index = slot.index();
        let Some(occupied) = self.occupied.get(index) else {
            return Err(AttachmentError::MissingSlot(slot));
        };
        if !occupied {
            return Err(AttachmentError::VacantSlot(slot));
        }
        let edges = &mut self.live_edges[index];
        *edges = edges
            .checked_add(1)
            .ok_or(AttachmentError::LiveEdgeOverflow(slot))?;
        Ok(())
    }

    /// Consume the scan after the higher layer completes its root inventory.
    pub fn complete(self) -> CompletedAttachmentScan {
        CompletedAttachmentScan {
            ticket: self.ticket,
            occupied: self.occupied,
            live_edges: self.live_edges,
        }
    }
}

/// Completed stopped-process scan that can mint one quiescence capability.
#[must_use = "a completed scan should prove or reject one slot replacement"]
pub struct CompletedAttachmentScan {
    ticket: AttachmentAccessTicket,
    occupied: Vec<bool>,
    live_edges: Vec<u64>,
}

impl CompletedAttachmentScan {
    /// Consume the complete scan to prove that `slot` has no live edges.
    pub fn prove_quiescent(
        self,
        slot: ExternalOwnerSlot,
    ) -> Result<AttachmentQuiescence, AttachmentError> {
        let index = slot.index();
        if index >= self.occupied.len() {
            return Err(AttachmentError::MissingSlot(slot));
        }
        let edges = self.live_edges[index];
        if edges != 0 {
            return Err(AttachmentError::SlotStillLive { slot, edges });
        }
        Ok(AttachmentQuiescence {
            ticket: self.ticket,
            slot,
        })
    }
}

/// Non-cloneable capability for one quiescent slot at one exact table epoch.
#[must_use = "quiescence is consumed by one slot mutation"]
pub struct AttachmentQuiescence {
    ticket: AttachmentAccessTicket,
    slot: ExternalOwnerSlot,
}

impl fmt::Debug for AttachmentQuiescence {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AttachmentQuiescence")
            .field("slot", &self.slot)
            .field("epoch", &self.ticket.epoch)
            .finish_non_exhaustive()
    }
}

/// Result of segment adoption or live-graph integration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AttachmentPartitionOutcome {
    slot: ExternalOwnerSlot,
    kept: usize,
    released: usize,
    epoch: NonZeroU64,
    vacant: bool,
}

impl AttachmentPartitionOutcome {
    /// Slot whose authority changed.
    #[must_use]
    pub const fn slot(self) -> ExternalOwnerSlot {
        self.slot
    }

    /// Carriers moved into the replacement authority.
    #[must_use]
    pub const fn kept(self) -> usize {
        self.kept
    }

    /// Dead carriers released by the operation.
    #[must_use]
    pub const fn released(self) -> usize {
        self.released
    }

    /// New global table epoch.
    #[must_use]
    pub const fn epoch(self) -> NonZeroU64 {
        self.epoch
    }

    /// Whether integration removed the now-empty attachment slot.
    #[must_use]
    pub const fn is_vacant(self) -> bool {
        self.vacant
    }
}

/// Generic external attachment-table lifetime nucleus.
///
/// The table owns only manifest authority and a global nonzero epoch. A future
/// process `RegionSet` pairs each occupied slot with its payload storage and
/// performs address validation. Direct process-word projection never consults
/// this type. External projection may borrow it only after the external tag is
/// selected. A higher-layer fragment owner must keep this type private and
/// guard partition calls with its own unique-state capability. This table does
/// not enforce or represent irreversible shared-fragment states.
#[must_use = "dropping an attachment table closes all manifest owners"]
pub struct ExternalAttachmentTable<L> {
    domain: ExternalManifestDomain,
    generation: ManifestGeneration,
    epoch: NonZeroU64,
    replacement_terminal: bool,
    slots: Vec<Option<ExternalManifest<L>>>,
    close_recorded: bool,
}

impl<L> ExternalAttachmentTable<L> {
    /// Exact table generation within its VM manifest domain.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.generation
    }

    /// Current global nonzero replacement epoch.
    #[must_use]
    pub const fn epoch(&self) -> NonZeroU64 {
        self.epoch
    }

    /// Whether epoch exhaustion permanently disabled slot replacement.
    #[must_use]
    pub const fn replacement_is_terminal(&self) -> bool {
        self.replacement_terminal
    }

    /// Capture one access ticket for a stopped process scope.
    #[must_use]
    pub fn access_ticket(&self) -> AttachmentAccessTicket {
        AttachmentAccessTicket {
            domain: self.domain.clone(),
            table_generation: self.generation,
            epoch: self.epoch,
        }
    }

    fn validate_ticket(&self, ticket: &AttachmentAccessTicket) -> Result<(), AttachmentError> {
        if !self.domain.same_domain(&ticket.domain) {
            return Err(AttachmentError::ForeignDomain);
        }
        if self.generation != ticket.table_generation {
            return Err(AttachmentError::ForeignTable);
        }
        if self.epoch != ticket.epoch {
            return Err(AttachmentError::StaleEpoch {
                expected: self.epoch,
                actual: ticket.epoch,
            });
        }
        Ok(())
    }

    fn validate_quiescence(&self, proof: &AttachmentQuiescence) -> Result<(), AttachmentError> {
        self.validate_ticket(&proof.ticket)
    }

    fn next_replacement_epoch(&mut self) -> Result<NonZeroU64, AttachmentError> {
        if self.replacement_terminal {
            return Err(AttachmentError::ReplacementTerminal);
        }
        let Some(next) = self.epoch.get().checked_add(1).and_then(NonZeroU64::new) else {
            self.replacement_terminal = true;
            return Err(AttachmentError::EpochExhausted);
        };
        Ok(next)
    }

    fn validate_manifest_domain(
        &self,
        manifest: &ExternalManifest<L>,
    ) -> Result<(), AttachmentError> {
        if !self.domain.same_vm(manifest.domain()) {
            let counters = &self.domain.0.counters;
            counters.add(&counters.cross_vm_rejections, 1);
            return Err(AttachmentError::ForeignDomain);
        }
        if !self.domain.same_domain(manifest.domain()) {
            let counters = &self.domain.0.counters;
            counters.add(&counters.cross_vm_rejections, 1);
            return Err(AttachmentError::ForeignDomain);
        }
        Ok(())
    }

    /// Append one unique manifest in a never-before-used owner slot.
    ///
    /// Empty holes are deliberately skipped. Reusing a prior slot requires a
    /// consuming quiescence capability and [`Self::attach_reusing`].
    pub fn attach(
        &mut self,
        mut manifest: ExternalManifest<L>,
    ) -> Result<ExternalOwnerSlot, AttachmentCarrierError<L>> {
        if let Err(error) = self.validate_manifest_domain(&manifest) {
            return Err(AttachmentCarrierError { manifest, error });
        }
        if self.slots.len() >= MAX_EXTERNAL_OWNER_SLOT as usize {
            return Err(AttachmentCarrierError {
                manifest,
                error: AttachmentError::SlotExhausted,
            });
        }
        if self.slots.try_reserve(1).is_err() {
            return Err(AttachmentCarrierError {
                manifest,
                error: AttachmentError::Plan(ManifestPlanError::Storage),
            });
        }
        let slot = ExternalOwnerSlot::from_index(self.slots.len())
            .expect("the 28-bit slot bound was checked");
        manifest.location = ManifestAuthorityLocation::Attached;
        manifest.batch.domain.record_transition(manifest.len());
        self.slots.push(Some(manifest));
        Ok(slot)
    }

    /// Borrow one occupied slot after exact domain, table, and epoch checks.
    pub fn get(
        &self,
        ticket: &AttachmentAccessTicket,
        slot: ExternalOwnerSlot,
    ) -> Result<AttachedManifestRef<'_, L>, AttachmentError> {
        self.validate_ticket(ticket)?;
        let manifest = self
            .slots
            .get(slot.index())
            .ok_or(AttachmentError::MissingSlot(slot))?
            .as_ref()
            .ok_or(AttachmentError::VacantSlot(slot))?;
        Ok(AttachedManifestRef { slot, manifest })
    }

    /// Begin one bounded stopped-process edge scan from an exact ticket.
    pub fn begin_stopped_scan(
        &self,
        ticket: AttachmentAccessTicket,
    ) -> Result<AttachmentScan, AttachmentError> {
        self.validate_ticket(&ticket)?;
        let mut occupied = Vec::new();
        let mut live_edges = Vec::new();
        occupied
            .try_reserve_exact(self.slots.len())
            .map_err(|_| AttachmentError::Plan(ManifestPlanError::Storage))?;
        live_edges
            .try_reserve_exact(self.slots.len())
            .map_err(|_| AttachmentError::Plan(ManifestPlanError::Storage))?;
        occupied.extend(self.slots.iter().map(Option::is_some));
        live_edges.resize(self.slots.len(), 0);
        Ok(AttachmentScan {
            ticket,
            occupied,
            live_edges,
        })
    }

    /// Replace one occupied quiescent slot with an independently built owner.
    pub fn replace_quiescent(
        &mut self,
        proof: AttachmentQuiescence,
        mut replacement: ExternalManifest<L>,
    ) -> Result<(), AttachmentCarrierError<L>> {
        if let Err(error) = self.validate_quiescence(&proof) {
            return Err(AttachmentCarrierError {
                manifest: replacement,
                error,
            });
        }
        if let Err(error) = self.validate_manifest_domain(&replacement) {
            return Err(AttachmentCarrierError {
                manifest: replacement,
                error,
            });
        }
        let index = proof.slot.index();
        match self.slots.get(index) {
            None => {
                return Err(AttachmentCarrierError {
                    manifest: replacement,
                    error: AttachmentError::MissingSlot(proof.slot),
                });
            }
            Some(None) => {
                return Err(AttachmentCarrierError {
                    manifest: replacement,
                    error: AttachmentError::VacantSlot(proof.slot),
                });
            }
            Some(Some(_)) => {}
        }
        let next_epoch = match self.next_replacement_epoch() {
            Ok(epoch) => epoch,
            Err(error) => {
                return Err(AttachmentCarrierError {
                    manifest: replacement,
                    error,
                });
            }
        };
        replacement.location = ManifestAuthorityLocation::Attached;
        replacement
            .batch
            .domain
            .record_transition(replacement.len());
        let retired = self.slots[index].replace(replacement);
        self.epoch = next_epoch;
        let counters = &self.domain.0.counters;
        counters.add(&counters.attachment_replacements, 1);
        drop(retired);
        Ok(())
    }

    /// Reuse one vacant slot after consuming a fresh stopped-scan proof.
    pub fn attach_reusing(
        &mut self,
        proof: AttachmentQuiescence,
        mut manifest: ExternalManifest<L>,
    ) -> Result<(), AttachmentCarrierError<L>> {
        if let Err(error) = self.validate_quiescence(&proof) {
            return Err(AttachmentCarrierError { manifest, error });
        }
        if let Err(error) = self.validate_manifest_domain(&manifest) {
            return Err(AttachmentCarrierError { manifest, error });
        }
        let index = proof.slot.index();
        match self.slots.get(index) {
            None => {
                return Err(AttachmentCarrierError {
                    manifest,
                    error: AttachmentError::MissingSlot(proof.slot),
                });
            }
            Some(Some(_)) => {
                return Err(AttachmentCarrierError {
                    manifest,
                    error: AttachmentError::OccupiedSlot(proof.slot),
                });
            }
            Some(None) => {}
        }
        let next_epoch = match self.next_replacement_epoch() {
            Ok(epoch) => epoch,
            Err(error) => return Err(AttachmentCarrierError { manifest, error }),
        };
        manifest.location = ManifestAuthorityLocation::Attached;
        manifest.batch.domain.record_transition(manifest.len());
        self.slots[index] = Some(manifest);
        self.epoch = next_epoch;
        let counters = &self.domain.0.counters;
        counters.add(&counters.attachment_replacements, 1);
        Ok(())
    }

    /// Adopt one self-contained segment and release every other lease.
    ///
    /// The explicit plan must keep exactly entries whose metadata names
    /// `segment`; any mismatch rejects the whole operation before a carrier
    /// moves. This partitions carrier authority only. The higher fragment
    /// owner must separately require its unique-state capability and move the
    /// corresponding storage and root inventory in the same transaction.
    pub fn adopt_segment(
        &mut self,
        proof: AttachmentQuiescence,
        segment: ManifestSegment,
        plan: ManifestPartitionPlan,
    ) -> Result<AttachmentPartitionOutcome, AttachmentError> {
        self.partition_quiescent(
            proof,
            plan,
            ManifestAuthorityLocation::Attached,
            Some(segment),
            false,
        )
    }

    /// Integrate the plan's live subset and retire an empty source slot.
    ///
    /// This partitions carrier authority only. A higher fragment owner is
    /// responsible for refusing shared owners and integrating graph storage.
    pub fn integrate(
        &mut self,
        proof: AttachmentQuiescence,
        plan: ManifestPartitionPlan,
    ) -> Result<AttachmentPartitionOutcome, AttachmentError> {
        self.partition_quiescent(proof, plan, ManifestAuthorityLocation::Attached, None, true)
    }

    fn partition_quiescent(
        &mut self,
        proof: AttachmentQuiescence,
        plan: ManifestPartitionPlan,
        next_location: ManifestAuthorityLocation,
        required_segment: Option<ManifestSegment>,
        vacate_empty: bool,
    ) -> Result<AttachmentPartitionOutcome, AttachmentError> {
        self.validate_quiescence(&proof)?;
        let index = proof.slot.index();
        let manifest = self
            .slots
            .get(index)
            .ok_or(AttachmentError::MissingSlot(proof.slot))?
            .as_ref()
            .ok_or(AttachmentError::VacantSlot(proof.slot))?;
        let prepared = plan.prepare(manifest).map_err(AttachmentError::Plan)?;
        if let Some(segment) = required_segment {
            for (entry, decision) in manifest.batch.entries().iter().zip(&prepared.entries) {
                let expected = if entry.metadata.segment() == segment {
                    ManifestDisposition::Keep
                } else {
                    ManifestDisposition::Release
                };
                if decision.disposition != expected {
                    return Err(AttachmentError::Plan(ManifestPlanError::SegmentMismatch(
                        entry.id,
                    )));
                }
            }
        }
        let kept_count = prepared
            .entries
            .iter()
            .filter(|entry| entry.disposition == ManifestDisposition::Keep)
            .count();
        let released_count = prepared.entries.len() - kept_count;
        let next_epoch = self.next_replacement_epoch()?;
        let manifest = self.slots[index]
            .take()
            .expect("validated occupied slot remains occupied");
        let partition = match manifest.partition_prepared(prepared, next_location) {
            Ok(partition) => partition,
            Err((manifest, error)) => {
                self.slots[index] = Some(manifest);
                return Err(AttachmentError::Plan(error));
            }
        };
        let retained = partition.into_retained();
        let vacant = vacate_empty && retained.is_empty();
        if vacant {
            drop(retained);
        } else {
            self.slots[index] = Some(retained);
        }
        self.epoch = next_epoch;
        let counters = &self.domain.0.counters;
        counters.add(&counters.attachment_replacements, 1);
        if required_segment.is_some() {
            counters.add(&counters.segment_adoptions, 1);
        } else if vacate_empty {
            counters.add(&counters.integrations, 1);
        }
        Ok(AttachmentPartitionOutcome {
            slot: proof.slot,
            kept: kept_count,
            released: released_count,
            epoch: next_epoch,
            vacant,
        })
    }

    /// Close the attachment table and release every remaining carrier.
    pub fn close(mut self) {
        self.record_close();
        drop(self);
    }

    fn record_close(&mut self) {
        if self.close_recorded {
            return;
        }
        let counters = &self.domain.0.counters;
        counters.add(&counters.attachment_table_closes, 1);
        self.close_recorded = true;
    }
}

impl<L> Drop for ExternalAttachmentTable<L> {
    fn drop(&mut self) {
        self.record_close();
    }
}

impl<L> fmt::Debug for ExternalAttachmentTable<L> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ExternalAttachmentTable")
            .field("generation", &self.generation)
            .field("epoch", &self.epoch)
            .field("replacement_terminal", &self.replacement_terminal)
            .field("slots", &self.slots.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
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

        fn reacquire_explicitly(&self) -> Self {
            match self {
                Self::Binary(storage) => Self::Binary(storage.clone()),
                Self::Resource(resource) => Self::Resource(resource.clone()),
                Self::Magic(payload) => Self::Magic(payload.clone()),
            }
        }

        fn kind(&self) -> ExternalLeaseKind {
            match self {
                Self::Binary(_) => ExternalLeaseKind::Binary,
                Self::Resource(_) => ExternalLeaseKind::Resource,
                Self::Magic(_) => ExternalLeaseKind::Magic,
            }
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
                | ExternalLeaseKind::PersistentMap
                | ExternalLeaseKind::DetachedLegacy => {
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

    fn attach(
        table: &mut ExternalAttachmentTable<TermCarrier>,
        manifest: ExternalManifest<TermCarrier>,
    ) -> ExternalOwnerSlot {
        match table.attach(manifest) {
            Ok(slot) => slot,
            Err(_) => panic!("test manifest attaches"),
        }
    }

    fn quiescence(
        table: &ExternalAttachmentTable<TermCarrier>,
        slot: ExternalOwnerSlot,
    ) -> AttachmentQuiescence {
        table
            .begin_stopped_scan(table.access_ticket())
            .expect("ticket is current")
            .complete()
            .prove_quiescent(slot)
            .expect("slot has no reported word edges")
    }

    fn plan(
        generation: ManifestGeneration,
        decisions: &[(ManifestLeaseId, ManifestDisposition)],
    ) -> ManifestPartitionPlan {
        let mut plan = ManifestPartitionPlan::new(generation);
        for &(id, disposition) in decisions {
            plan.push(id, disposition)
                .expect("test partition plan admits its decision");
        }
        plan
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
    fn partition_rejects_every_invalid_plan_before_moving() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (manifest, ids) = build_manifest(&domain, real_leases(&counters));
        let generation = manifest.generation();

        let incomplete = plan(generation, &[(ids[0], ManifestDisposition::Keep)]);
        let (manifest, error) = manifest
            .partition(incomplete)
            .expect_err("incomplete plan must preserve its source")
            .into_parts();
        assert_eq!(
            error,
            ManifestPlanError::Incomplete {
                expected: 3,
                actual: 1,
            }
        );
        assert_eq!(manifest.len(), 3);

        let wrong_generation = ManifestGeneration(
            NonZeroU64::new(generation.get().get() + 1).expect("next generation is nonzero"),
        );
        let wrong_generation_plan = plan(
            wrong_generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Release),
                (ids[2], ManifestDisposition::Keep),
            ],
        );
        let (manifest, error) = manifest
            .partition(wrong_generation_plan)
            .expect_err("wrong-generation plan must preserve its source")
            .into_parts();
        assert_eq!(
            error,
            ManifestPlanError::WrongGeneration {
                expected: generation,
                actual: wrong_generation,
            }
        );

        let unknown = ManifestLeaseId(NonZeroU32::new(99).expect("unknown id is nonzero"));
        let unknown_plan = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Release),
                (unknown, ManifestDisposition::Keep),
            ],
        );
        let (manifest, error) = manifest
            .partition(unknown_plan)
            .expect_err("sparse unknown id must preserve its source")
            .into_parts();
        assert_eq!(error, ManifestPlanError::Unknown(unknown));

        let duplicate = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[0], ManifestDisposition::Release),
                (ids[2], ManifestDisposition::Keep),
            ],
        );
        let (manifest, error) = manifest
            .partition(duplicate)
            .expect_err("duplicate plan must preserve its source")
            .into_parts();
        assert_eq!(error, ManifestPlanError::Duplicate(ids[0]));
        assert_eq!(manifest.len(), 3);
        assert_eq!(counters.resource_drops(), 0);

        let valid = plan(
            generation,
            &[
                (ids[2], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Release),
                (ids[0], ManifestDisposition::Keep),
            ],
        );
        let partition = manifest.partition(valid).expect("complete plan applies");
        assert_eq!(partition.released(), 1);
        let retained = partition.into_retained();
        let kinds: Vec<_> = retained
            .leases()
            .map(|lease| lease.carrier().kind())
            .collect();
        assert_eq!(
            kinds,
            vec![ExternalLeaseKind::Binary, ExternalLeaseKind::Magic]
        );
        assert_eq!(counters.resource_drops(), 1);
        retained.retire();
        assert_triplet_conserved(&domain);
    }

    #[test]
    fn stopped_scan_drives_segment_adoption_integration_and_slot_reuse() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (manifest, ids) = build_manifest(&domain, real_leases(&counters));
        let generation = manifest.generation();
        let mut table = domain
            .open_attachment_table()
            .expect("domain opens attachment table");
        let slot = attach(&mut table, manifest);
        let initial_ticket = table.access_ticket();
        let stale_proof = quiescence(&table, slot);

        let mut live_scan = table
            .begin_stopped_scan(initial_ticket.clone())
            .expect("initial ticket is current");
        live_scan
            .record_live_edge(slot)
            .expect("occupied slot accepts an edge");
        let error = live_scan
            .complete()
            .prove_quiescent(slot)
            .expect_err("reported live edge blocks quiescence");
        assert_eq!(error, AttachmentError::SlotStillLive { slot, edges: 1 });

        let wrong_segment_plan = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Keep),
                (ids[2], ManifestDisposition::Keep),
            ],
        );
        let error = table
            .adopt_segment(
                quiescence(&table, slot),
                ManifestSegment::new(1),
                wrong_segment_plan,
            )
            .expect_err("segment plan must exactly classify its entries");
        assert_eq!(
            error,
            AttachmentError::Plan(ManifestPlanError::SegmentMismatch(ids[1]))
        );
        assert_eq!(table.epoch().get(), 1);

        let adoption_plan = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Release),
                (ids[2], ManifestDisposition::Keep),
            ],
        );
        let adopted = table
            .adopt_segment(
                quiescence(&table, slot),
                ManifestSegment::new(1),
                adoption_plan,
            )
            .expect("matching segment plan adopts");
        assert_eq!(adopted.kept(), 2);
        assert_eq!(adopted.released(), 1);
        assert_eq!(adopted.epoch().get(), 2);
        assert!(!adopted.is_vacant());
        assert_eq!(counters.resource_drops(), 1);
        assert!(matches!(
            table.get(&initial_ticket, slot),
            Err(AttachmentError::StaleEpoch { .. })
        ));
        let stale_replacement = domain
            .begin_manifest::<TermCarrier>()
            .expect("domain accepts empty stale replacement")
            .seal();
        let (stale_replacement, error) = table
            .replace_quiescent(stale_proof, stale_replacement)
            .expect_err("old quiescence proof cannot mutate a new epoch")
            .into_parts();
        assert!(matches!(error, AttachmentError::StaleEpoch { .. }));
        stale_replacement.retire();
        let current = table.access_ticket();
        assert_eq!(
            table
                .get(&current, slot)
                .expect("adopted slot is live")
                .location(),
            &ManifestAuthorityLocation::Attached
        );

        let integration_plan = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Release),
                (ids[2], ManifestDisposition::Release),
            ],
        );
        let integrated = table
            .integrate(quiescence(&table, slot), integration_plan)
            .expect("dead remainder integrates to a vacant slot");
        assert_eq!(integrated.kept(), 0);
        assert_eq!(integrated.released(), 2);
        assert!(integrated.is_vacant());
        assert_eq!(integrated.epoch().get(), 3);
        assert_triplet_conserved(&domain);

        let (appended, _) = build_manifest(
            &domain,
            vec![(
                metadata(ExternalLeaseKind::Binary, 44, 0),
                TermCarrier::binary(&counters),
            )],
        );
        let appended_slot = attach(&mut table, appended);
        assert_eq!(appended_slot.get().get(), 2);
        assert_eq!(table.epoch().get(), 3);

        let (reused, _) = build_manifest(
            &domain,
            vec![(
                metadata(ExternalLeaseKind::Magic, 55, 0),
                TermCarrier::magic(&counters),
            )],
        );
        let proof = quiescence(&table, slot);
        table
            .attach_reusing(proof, reused)
            .unwrap_or_else(|_| panic!("quiescence permits explicit slot reuse"));
        assert_eq!(table.epoch().get(), 4);
        table.close();
        assert_eq!(counters.force_closes(), 0);
        assert_eq!(
            domain.conservation().outstanding(),
            Some(ManifestKindCounts::default())
        );
    }

    #[test]
    fn segment_partition_counts_each_shared_descriptor_carrier() {
        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let payload_drops = Arc::new(AtomicU64::new(0));
        let storage = counted_binary_storage(
            b"shared across segment descriptors".to_vec(),
            Arc::clone(&payload_drops),
        );
        let (manifest, ids) = build_manifest(
            &domain,
            vec![
                (
                    metadata(ExternalLeaseKind::Binary, 77, 1),
                    TermCarrier::Binary(storage.clone()),
                ),
                (
                    metadata(ExternalLeaseKind::Binary, 77, 2),
                    TermCarrier::Binary(storage),
                ),
            ],
        );
        let generation = manifest.generation();
        let mut table = domain
            .open_attachment_table()
            .expect("domain opens attachment table");
        let slot = attach(&mut table, manifest);
        let adoption = plan(
            generation,
            &[
                (ids[0], ManifestDisposition::Keep),
                (ids[1], ManifestDisposition::Release),
            ],
        );

        table
            .adopt_segment(quiescence(&table, slot), ManifestSegment::new(1), adoption)
            .expect("segment one adopts its descriptor carrier");
        assert_eq!(domain.conservation().released.binary, 1);
        assert_eq!(payload_drops.load(Ordering::Relaxed), 0);

        table.close();
        assert!(domain.conservation().is_fully_released());
        assert_eq!(payload_drops.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn cross_vm_attachment_requires_explicit_concrete_reacquisition() {
        let (_source_owner, source) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("source VM accepts a manifest domain");
        let (_destination_owner, destination) =
            ExternalManifestVmOwner::new(VmIdentityDomain::new())
                .expect("destination VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (source_manifest, _) = build_manifest(&source, real_leases(&counters));
        let mut destination_table = destination
            .open_attachment_table()
            .expect("destination opens attachment table");

        let (source_manifest, error) = destination_table
            .attach(source_manifest)
            .expect_err("direct cross-VM attachment must be rejected")
            .into_parts();
        assert_eq!(error, AttachmentError::ForeignDomain);
        assert_eq!(destination.conservation().cross_vm_rejections, 1);

        let destination_manifest = source_manifest
            .reacquire_for(&destination, |_source_domain, lease| {
                Ok::<_, Infallible>(ReacquiredManifestLease::new(
                    lease.metadata(),
                    lease.carrier().reacquire_explicitly(),
                ))
            })
            .unwrap_or_else(|_| panic!("explicit carrier factory reacquires for destination"));
        assert_triplet_conserved(&source);
        assert_eq!(counters.binary_drops(), 0);
        assert_eq!(counters.resource_drops(), 0);
        assert_eq!(counters.magic_drops(), 0);

        attach(&mut destination_table, destination_manifest);
        destination_table.close();
        assert_triplet_conserved(&destination);
        assert_eq!(destination.conservation().destination_reacquisitions, 3);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn partial_reacquisition_failure_returns_source_and_drops_destination_prefix() {
        let (_source_owner, source) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("source VM accepts a manifest domain");
        let (_destination_owner, destination) =
            ExternalManifestVmOwner::new(VmIdentityDomain::new())
                .expect("destination VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (source_manifest, _) = build_manifest(&source, real_leases(&counters));

        let error = source_manifest
            .reacquire_for(&destination, |_source_domain, lease| {
                if lease.metadata().kind() == ExternalLeaseKind::Resource {
                    return Err("resource adapter rejected destination");
                }
                Ok(ReacquiredManifestLease::new(
                    lease.metadata(),
                    lease.carrier().reacquire_explicitly(),
                ))
            })
            .expect_err("factory failure returns intact source authority");
        let (source_manifest, reason) = error.into_parts();
        assert!(matches!(reason, ManifestReacquireFailure::Factory(_)));
        assert_eq!(source_manifest.len(), 3);
        let destination_conservation = destination.conservation();
        assert_eq!(destination_conservation.acquired.binary, 1);
        assert_eq!(destination_conservation.released.binary, 1);
        assert!(destination_conservation.is_fully_released());
        assert_eq!(counters.binary_drops(), 0);
        assert_eq!(counters.resource_drops(), 0);
        assert_eq!(counters.magic_drops(), 0);

        source_manifest.retire();
        assert_triplet_conserved(&source);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn production_counter_storage_is_fixed_and_off_word_projection() {
        assert_eq!(
            std::mem::size_of::<DomainCounters>(),
            24 * std::mem::size_of::<AtomicU64>() + 8
        );
        assert_eq!(
            std::mem::size_of::<ExternalManifestDomain>(),
            std::mem::size_of::<Arc<ManifestDomainState>>()
        );
        assert_eq!(
            std::mem::size_of::<ExternalAttachmentTable<()>>(),
            std::mem::size_of::<ExternalManifest<()>>() + std::mem::size_of::<u64>()
        );
        assert_eq!(std::mem::size_of::<ExternalOwnerSlot>(), 4);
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
        let empty_plan = ManifestPartitionPlan::new(manifest.generation());
        let manifest = manifest
            .partition(empty_plan)
            .expect("empty complete plan partitions")
            .into_retained();
        assert_eq!(TEST_COUNTER_RMWS.with(std::cell::Cell::get), 0);

        let mut table = domain
            .open_attachment_table()
            .expect("domain opens attachment table");
        attach(&mut table, manifest);
        assert_eq!(TEST_COUNTER_RMWS.with(std::cell::Cell::get), 0);
        table.close();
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
        let mut process_table = domain
            .open_attachment_table()
            .expect("process opens attachment table");
        attach(&mut process_table, manifest);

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

        process_table.close();
        assert_triplet_conserved(&domain);
        assert_eq!(domain.conservation().attachment_table_closes, 1);
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }

    #[test]
    fn generation_and_epoch_exhaustion_are_terminal_without_replacement() {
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

        let (_vm_owner, domain) = ExternalManifestVmOwner::new(VmIdentityDomain::new())
            .expect("active VM accepts a manifest domain");
        let counters = CarrierCounters::default();
        let (original, _) = build_manifest(
            &domain,
            vec![(
                metadata(ExternalLeaseKind::Binary, 1, 0),
                TermCarrier::binary(&counters),
            )],
        );
        let original_generation = original.generation();
        let mut table = domain
            .open_attachment_table()
            .expect("domain opens attachment table");
        let slot = attach(&mut table, original);
        table.epoch = NonZeroU64::MAX;
        let max_ticket = table.access_ticket();

        let (replacement, _) = build_manifest(
            &domain,
            vec![(
                metadata(ExternalLeaseKind::Magic, 2, 0),
                TermCarrier::magic(&counters),
            )],
        );
        let (replacement, error) = table
            .replace_quiescent(quiescence(&table, slot), replacement)
            .expect_err("maximum epoch rejects replacement")
            .into_parts();
        assert_eq!(error, AttachmentError::EpochExhausted);
        assert!(table.replacement_is_terminal());
        assert_eq!(table.epoch(), NonZeroU64::MAX);
        assert_eq!(
            table
                .get(&max_ticket, slot)
                .expect("failed replacement preserves old slot")
                .generation(),
            original_generation
        );
        replacement.retire();

        let (later, _) = build_manifest(
            &domain,
            vec![(
                metadata(ExternalLeaseKind::Resource, 3, 0),
                TermCarrier::resource(&counters),
            )],
        );
        let (later, error) = table
            .replace_quiescent(quiescence(&table, slot), later)
            .expect_err("terminal table rejects every later replacement")
            .into_parts();
        assert_eq!(error, AttachmentError::ReplacementTerminal);
        later.retire();
        table.close();
        assert_eq!(
            domain.conservation().outstanding(),
            Some(ManifestKindCounts::default())
        );
        assert_eq!(counters.binary_drops(), 1);
        assert_eq!(counters.resource_drops(), 1);
        assert_eq!(counters.magic_drops(), 1);
        assert_eq!(counters.force_closes(), 0);
    }
}
