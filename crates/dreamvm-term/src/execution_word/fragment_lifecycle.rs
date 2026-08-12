//! Local immutable `fragment-v1` ownership joined to the structural proof.
//!
//! This packet admits tuple, cons, finite-float, canonical boxed-bignum, and
//! VM-local Ref/Port/Pid scanners. None has an external descriptor position,
//! so the exact manifest is statically empty. Unique ownership can enter the
//! historical attachment precursor, enter the private B5 heap-copy precursor,
//! or irreversibly become immutable shared ownership. A shared root capability
//! always carries both the exact shared owner and its opaque [`RootId`]. The
//! last shared capability is the sole authority that retires the backing, root
//! group, manifest, and lifecycle registration.
//!
//! The historical attachment transfer stops at [`UniqueAttachmentCandidate`].
//! That value remains destination admission evidence, not an attached
//! Fragment. Separately, the private B5 heap-copy transfer consumes unique
//! backing into a destination-bound transit which retires on rejection,
//! cancellation, receiver loss, or unwind. That path uses no attachment,
//! compact-coordinate, publication-guard, or witness authority. Shared owners
//! have neither transfer path.

use core::convert::Infallible;
use core::marker::PhantomData;
#[cfg(test)]
use std::cell::Cell;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::VmIdentityDomain;
#[cfg(test)]
use crate::external_manifest::ManifestAuthorityLocation;
use crate::external_manifest::{
    ExternalManifest, ExternalManifestDomain, ManifestAttachmentTransitionRejection,
    ManifestDomainError, ManifestGeneration,
};
use crate::vm_identity::FragmentGenerationMintError;

#[cfg(test)]
use super::StructuralFragmentSealReport;
use super::structural_fragment::{
    FragmentNumericProjection, FragmentProjectionRejection, ResolvedFragmentRoot,
    ValidatedFragmentRootTable,
};
use super::term_domain::{
    FragmentHeapCopyBinding, FragmentHeapCopyBindingRejection, FragmentHeapCopyDestination,
    PublicationTargetClaim, RegionOwnerGeneration, TermDomainClockRejection, TermScopeEpoch,
};
use super::{FragmentBackingRejection, FragmentBackingV1, ValidatedFragmentStorageProof};

fn increment(counter: &AtomicU64, name: &str) {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(1)
        })
        .unwrap_or_else(|_| panic!("{name} counter exhausted"));
}

fn try_add(counter: &AtomicU64, amount: u64) -> bool {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_add(amount)
        })
        .is_ok()
}

fn subtract(counter: &AtomicU64, amount: u64, name: &str) {
    counter
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |current| {
            current.checked_sub(amount)
        })
        .unwrap_or_else(|_| panic!("{name} counter underflow"));
}

#[cfg(test)]
std::thread_local! {
    static POST_JOIN_LIFECYCLE_FAULT: Cell<bool> = const { Cell::new(false) };
    static SHARED_ROOT_PUBLICATION_FAULT_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(test)]
fn arm_post_join_lifecycle_fault() {
    POST_JOIN_LIFECYCLE_FAULT.with(|armed| {
        assert!(!armed.replace(true), "post-join fault already armed");
    });
}

#[cfg(test)]
fn inject_post_join_lifecycle_fault() {
    if POST_JOIN_LIFECYCLE_FAULT.with(|armed| armed.replace(false)) {
        panic!("deterministic post-join lifecycle fault");
    }
}

#[cfg(test)]
fn arm_shared_root_publication_fault_after(published: usize) {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| {
        assert!(
            armed.replace(Some(published)).is_none(),
            "shared-root publication fault already armed"
        );
    });
}

#[cfg(test)]
fn inject_shared_root_publication_fault(published: usize) -> bool {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| {
        if armed.get() == Some(published) {
            armed.set(None);
            true
        } else {
            false
        }
    })
}

/// Exact empty manifest for the admitted local Fragment families.
///
/// `Infallible` makes acquiring a carrier impossible in safe Rust. The
/// lifecycle still owns and retires a real manifest generation.
#[doc(hidden)]
pub type LocalFragmentManifest = ExternalManifest<Infallible>;

/// Nonzero owner generation unique within one VM identity domain.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FragmentOwnerGeneration(NonZeroU64);

impl FragmentOwnerGeneration {
    /// Return the exact nonzero generation.
    #[must_use]
    pub const fn get(self) -> NonZeroU64 {
        self.0
    }
}

/// Opaque durable identity for one root in one exact Fragment root group.
///
/// This value grants no backing, word, coordinate, projection, or retirement
/// authority. Resolution remains private and requires the complete owning
/// group and backing. Cloning is confined to durable boundary values.
#[doc(hidden)]
#[derive(Clone)]
pub struct RootId {
    domain: Weak<FragmentDomainState>,
    generation: FragmentOwnerGeneration,
    ordinal: NonZeroU32,
}

impl fmt::Debug for RootId {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RootId(..)")
    }
}

/// Complete nonempty root identity group for one exact Fragment backing.
///
/// The group is move-only. It retains no strong reference to its domain and
/// cannot outlive or separate retirement from the backing that owns it.
#[doc(hidden)]
pub struct RootGroup {
    domain: Weak<FragmentDomainState>,
    generation: FragmentOwnerGeneration,
    roots: ValidatedFragmentRootTable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[allow(
    dead_code,
    reason = "slice 2 proves private resolution before a guarded projection consumer exists"
)]
pub(super) enum RootResolutionRejection {
    DomainMismatch,
    GenerationMismatch,
    UnknownRoot,
    InvalidTarget,
}

impl RootGroup {
    fn mint(
        domain: &FragmentVmDomain,
        generation: FragmentOwnerGeneration,
        roots: ValidatedFragmentRootTable,
    ) -> Self {
        debug_assert_ne!(roots.count().get(), 0);
        Self {
            domain: Arc::downgrade(&domain.0),
            generation,
            roots,
        }
    }

    fn generation(&self) -> FragmentOwnerGeneration {
        self.generation
    }

    fn retained_requested_allocations(&self) -> u64 {
        self.roots.retained_requested_allocations()
    }

    #[allow(
        dead_code,
        reason = "slice 2 proves root identity before a guarded carrier consumer exists"
    )]
    fn root_id(&self, index: usize) -> Option<RootId> {
        let ordinal = u32::try_from(index.checked_add(1)?)
            .ok()
            .and_then(NonZeroU32::new)?;
        (ordinal <= self.roots.count()).then(|| RootId {
            domain: self.domain.clone(),
            generation: self.generation,
            ordinal,
        })
    }

    #[allow(
        dead_code,
        reason = "slice 2 proves root identity before a guarded projection consumer exists"
    )]
    fn location_for(
        &self,
        root: &RootId,
    ) -> Result<super::FragmentRootLocation, RootResolutionRejection> {
        if !Weak::ptr_eq(&self.domain, &root.domain) {
            return Err(RootResolutionRejection::DomainMismatch);
        }
        if self.generation != root.generation {
            return Err(RootResolutionRejection::GenerationMismatch);
        }
        self.roots
            .location(root.ordinal)
            .ok_or(RootResolutionRejection::UnknownRoot)
    }
}

impl fmt::Debug for RootGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RootGroup(..)")
    }
}

/// Non-authoritative destination identity carried across unique transfer.
///
/// Only the private term-domain publication target can mint this claim. It
/// does not reserve a `RegionSet` slot. The guarded RegionSet installer must
/// consume the admitted candidate under a guard and atomically revalidate the
/// marker-owned values against live destination state.
#[doc(hidden)]
#[derive(Clone)]
pub struct FragmentAttachmentDestinationClaim {
    publication: PublicationTargetClaim,
}

impl FragmentAttachmentDestinationClaim {
    #[allow(
        dead_code,
        reason = "slice 3 reserves the target-owned claim before a guarded installation consumer exists"
    )]
    pub(super) fn from_publication_target(publication: PublicationTargetClaim) -> Self {
        Self { publication }
    }

    /// Intended destination generation.
    #[must_use]
    pub const fn generation(&self) -> RegionOwnerGeneration {
        self.publication.generation()
    }

    /// Intended destination replacement epoch.
    #[must_use]
    pub const fn epoch(&self) -> TermScopeEpoch {
        self.publication.epoch()
    }

    /// Whether this destination names `vm`.
    #[must_use]
    pub fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.publication.belongs_to_vm(vm)
    }

    fn same_claim(&self, other: &Self) -> bool {
        self.publication.same_target(&other.publication)
    }
}

impl fmt::Debug for FragmentAttachmentDestinationClaim {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("FragmentAttachmentDestinationClaim")
            .field("generation", &self.generation())
            .field("epoch", &self.epoch())
            .finish_non_exhaustive()
    }
}

/// Stable identity fields carried beside one unique Fragment transfer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UniqueFragmentIdentity {
    fragment_generation: FragmentOwnerGeneration,
    manifest_generation: ManifestGeneration,
}

impl UniqueFragmentIdentity {
    /// Exact Fragment owner generation.
    #[must_use]
    pub const fn fragment_generation(self) -> FragmentOwnerGeneration {
        self.fragment_generation
    }

    /// Exact external-manifest generation.
    #[must_use]
    pub const fn manifest_generation(self) -> ManifestGeneration {
        self.manifest_generation
    }
}

/// Cloneable metadata paired with a move-only in-transit Fragment owner.
///
/// This ticket grants no storage or attachment authority. Admission compares
/// it with the owner and the observed destination claim before producing a
/// pre-install candidate.
#[doc(hidden)]
#[derive(Clone)]
pub struct UniqueFragmentTransferTicket {
    source_vm: VmIdentityDomain,
    identity: UniqueFragmentIdentity,
    destination: FragmentAttachmentDestinationClaim,
}

impl UniqueFragmentTransferTicket {
    /// Fragment and manifest generations bound to this transfer.
    #[must_use]
    pub const fn identity(&self) -> UniqueFragmentIdentity {
        self.identity
    }

    /// Intended destination claim.
    #[must_use]
    pub const fn destination(&self) -> &FragmentAttachmentDestinationClaim {
        &self.destination
    }
}

impl fmt::Debug for UniqueFragmentTransferTicket {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UniqueFragmentTransferTicket")
            .field("identity", &self.identity)
            .field("destination", &self.destination)
            .finish_non_exhaustive()
    }
}

/// Why a Fragment protocol domain or build could not be created.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentBuildRejection {
    /// The manifest protocol domain belongs to another VM.
    ManifestVmMismatch,
    /// The supplied manifest came from another protocol domain.
    ManifestDomainMismatch,
    /// Local storage was paired with a nonempty manifest.
    NonEmptyManifest,
    /// The VM-lifetime Fragment owner has closed admission.
    DomainClosed,
    /// The VM identity is terminal.
    VmTerminal,
    /// The VM-wide nonzero Fragment generation space is exhausted.
    GenerationExhausted,
    /// Requested-byte accounting overflowed.
    AccountingOverflow,
    /// A structural proof could not enter canonical Fragment backing.
    Backing(FragmentBackingRejection),
    /// The external-manifest domain could not mint an empty manifest.
    ManifestDomain(ManifestDomainError),
}

impl fmt::Display for FragmentBuildRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ManifestVmMismatch => {
                formatter.write_str("external-manifest domain belongs to another VM")
            }
            Self::ManifestDomainMismatch => {
                formatter.write_str("local Fragment manifest belongs to another protocol domain")
            }
            Self::NonEmptyManifest => {
                formatter.write_str("local Fragment manifest must be exactly empty")
            }
            Self::DomainClosed => formatter.write_str("Fragment VM domain is closed"),
            Self::VmTerminal => formatter.write_str("Fragment VM identity is terminal"),
            Self::GenerationExhausted => {
                formatter.write_str("Fragment owner generation space is exhausted")
            }
            Self::AccountingOverflow => {
                formatter.write_str("Fragment requested-byte accounting overflowed")
            }
            Self::Backing(error) => write!(formatter, "{error}"),
            Self::ManifestDomain(error) => write!(formatter, "{error}"),
        }
    }
}

impl std::error::Error for FragmentBuildRejection {}

/// Why a consuming unique transfer was rejected.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniqueFragmentTransferRejection {
    /// Cross-VM transfer requires a destination rebuild and lease reacquisition.
    DestinationVmMismatch,
    /// The intended destination VM is terminal.
    DestinationVmTerminal,
    /// The historical 5c attachment proof cannot encode an exported root.
    CompactAttachmentRootRequired,
}

/// Why the private B5 heap-copy admission rejected a consumed transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyAdmissionRejection {
    Binding(FragmentHeapCopyBindingRejection),
    SourceVmMismatch,
    SourceVmTerminal,
    NonEmptyManifest,
    AccountingPanicked,
}

impl fmt::Display for UniqueFragmentTransferRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::DestinationVmMismatch => {
                formatter.write_str("unique Fragment transfer targets another VM")
            }
            Self::DestinationVmTerminal => {
                formatter.write_str("unique Fragment transfer targets a terminal VM")
            }
            Self::CompactAttachmentRootRequired => formatter
                .write_str("unique Fragment attachment requires compact exported-root coordinates"),
        }
    }
}

impl std::error::Error for UniqueFragmentTransferRejection {}

/// Why a consuming unique-to-shared transition was rejected.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentShareRejection {
    /// The VM identity became terminal before shared publication.
    VmTerminal,
}

impl fmt::Display for FragmentShareRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VmTerminal => {
                formatter.write_str("shared Fragment publication targets a terminal VM")
            }
        }
    }
}

impl std::error::Error for FragmentShareRejection {}

/// Why one all-roots shared capability publication did not commit.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SharedRootPublicationRejection {
    /// The exact root-capability allocation could not be reserved.
    Storage,
    /// Root-capability accounting could not represent the complete batch.
    AccountingOverflow,
    /// Retained exact-start or owner qualification unexpectedly failed.
    InvalidRoot,
    /// A test-only deterministic fault interrupted private preparation.
    FaultInjected,
}

impl fmt::Display for SharedRootPublicationRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::Storage => "shared Fragment root-capability storage is unavailable",
            Self::AccountingOverflow => "shared Fragment root-capability accounting is exhausted",
            Self::InvalidRoot => "shared Fragment root lost exact owner qualification",
            Self::FaultInjected => "shared Fragment root publication fault was injected",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for SharedRootPublicationRejection {}

/// Why consuming destination admission rejected an in-transit Fragment.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UniqueFragmentAdmissionRejection {
    /// The presented ticket names another source VM.
    SourceVmMismatch,
    /// The presented ticket names another Fragment owner generation.
    FragmentGenerationMismatch,
    /// The presented ticket names another manifest generation.
    ManifestGenerationMismatch,
    /// The ticket's destination differs from the transfer's bound destination.
    TransferDestinationMismatch,
    /// The observed destination belongs to another VM.
    DestinationVmMismatch,
    /// The destination VM became terminal before admission.
    DestinationVmTerminal,
    /// The observed destination generation is stale or unrelated.
    DestinationGenerationMismatch,
    /// The observed destination replacement epoch is stale or unrelated.
    DestinationEpochMismatch,
}

impl fmt::Display for UniqueFragmentAdmissionRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::SourceVmMismatch => "transfer ticket source VM mismatch",
            Self::FragmentGenerationMismatch => "transfer ticket Fragment generation mismatch",
            Self::ManifestGenerationMismatch => "transfer ticket manifest generation mismatch",
            Self::TransferDestinationMismatch => "transfer ticket destination mismatch",
            Self::DestinationVmMismatch => "attachment destination VM mismatch",
            Self::DestinationVmTerminal => "attachment destination VM is terminal",
            Self::DestinationGenerationMismatch => "attachment destination generation mismatch",
            Self::DestinationEpochMismatch => "attachment destination epoch mismatch",
        };
        formatter.write_str(message)
    }
}

impl std::error::Error for UniqueFragmentAdmissionRejection {}

/// Load-tolerant cold-path lifecycle and retained-storage observation.
///
/// Each relaxed counter is exact. A concurrent snapshot may span transitions,
/// so conservation equations across several fields require quiescence. The
/// live backing rows observe the same physical allocations owned by a
/// RegionSet payload; they are never additive to that owner's physical total.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FragmentLifecycleSnapshot {
    /// Real Building owners created.
    pub builds: u64,
    /// Building owners consumed into `SealedUnique`.
    pub seals: u64,
    /// Building publications rejected after VM terminalization.
    pub seal_vm_terminal_rejections: u64,
    /// Unique owners irreversibly published as immutable shared owners.
    pub shares: u64,
    /// Unique-to-shared publications rejected after VM terminalization.
    pub share_vm_terminal_rejections: u64,
    /// Complete shared root-capability batches published.
    pub shared_root_publications: u64,
    /// Root capabilities published across complete shared batches.
    pub shared_root_capabilities: u64,
    /// Sealed owners consumed into `InTransit`.
    pub transfers: u64,
    /// Destination admission attempts.
    pub admission_attempts: u64,
    /// Admissions that produced a pre-install candidate.
    pub admitted_candidates: u64,
    /// Cross-VM transfer rejections.
    pub transfer_vm_rejections: u64,
    /// Terminal destination-VM transfer rejections.
    pub transfer_vm_terminal_rejections: u64,
    /// Source-VM admission rejections.
    pub source_vm_rejections: u64,
    /// Fragment-generation admission rejections.
    pub fragment_generation_rejections: u64,
    /// Manifest-generation admission rejections.
    pub manifest_generation_rejections: u64,
    /// Transfer-destination ticket rejections.
    pub transfer_destination_rejections: u64,
    /// Destination-VM admission rejections.
    pub destination_vm_rejections: u64,
    /// Terminal destination-VM admission rejections.
    pub destination_vm_terminal_rejections: u64,
    /// Destination-generation admission rejections.
    pub destination_generation_rejections: u64,
    /// Destination-epoch admission rejections.
    pub destination_epoch_rejections: u64,
    /// Final owner retirements across every state.
    pub retirements: u64,
    /// Exact currently live Fragment owner registrations.
    pub live_registrations: u64,
    /// Requested bytes retained by currently registered structural backings.
    pub live_backing_requested_bytes: u64,
    /// Live allocations retained by currently registered structural backings.
    pub live_backing_requested_allocations: u64,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FragmentHeapCopyLifecycleSnapshot {
    pub(super) admission_attempts: u64,
    pub(super) admitted_sources: u64,
    pub(super) domain_rejections: u64,
    pub(super) owner_generation_rejections: u64,
    pub(super) scope_epoch_rejections: u64,
    pub(super) destination_terminal_rejections: u64,
    pub(super) accounting_panics: u64,
}

struct FragmentDomainState {
    vm: VmIdentityDomain,
    manifest: ExternalManifestDomain,
    admission_open: Mutex<bool>,
    counters: FragmentDomainCounters,
}

#[derive(Default)]
struct FragmentDomainCounters {
    builds: AtomicU64,
    seals: AtomicU64,
    seal_vm_terminal_rejections: AtomicU64,
    shares: AtomicU64,
    share_vm_terminal_rejections: AtomicU64,
    shared_root_publications: AtomicU64,
    shared_root_capabilities: AtomicU64,
    transfers: AtomicU64,
    admission_attempts: AtomicU64,
    admitted_candidates: AtomicU64,
    transfer_vm_rejections: AtomicU64,
    transfer_vm_terminal_rejections: AtomicU64,
    source_vm_rejections: AtomicU64,
    fragment_generation_rejections: AtomicU64,
    manifest_generation_rejections: AtomicU64,
    transfer_destination_rejections: AtomicU64,
    destination_vm_rejections: AtomicU64,
    destination_vm_terminal_rejections: AtomicU64,
    destination_generation_rejections: AtomicU64,
    destination_epoch_rejections: AtomicU64,
    #[cfg(test)]
    heap_copy_admission_attempts: AtomicU64,
    #[cfg(test)]
    heap_copy_admitted_sources: AtomicU64,
    #[cfg(test)]
    heap_copy_domain_rejections: AtomicU64,
    #[cfg(test)]
    heap_copy_owner_generation_rejections: AtomicU64,
    #[cfg(test)]
    heap_copy_scope_epoch_rejections: AtomicU64,
    #[cfg(test)]
    heap_copy_destination_terminal_rejections: AtomicU64,
    #[cfg(test)]
    heap_copy_accounting_panics: AtomicU64,
    retirements: AtomicU64,
    live_registrations: AtomicU64,
    live_backing_requested_bytes: AtomicU64,
    live_backing_requested_allocations: AtomicU64,
}

/// Cloneable handle to one VM's minimum Fragment protocol domain.
#[doc(hidden)]
#[derive(Clone)]
pub struct FragmentVmDomain(Arc<FragmentDomainState>);

impl FragmentVmDomain {
    /// Mint the exact empty manifest required by admitted local storage.
    ///
    /// # Errors
    ///
    /// Returns [`FragmentBuildRejection::DomainClosed`] after VM-owner close,
    /// [`FragmentBuildRejection::VmTerminal`] after VM teardown, or
    /// [`FragmentBuildRejection::ManifestDomain`] when the bound manifest
    /// domain is terminal or its generation space is exhausted.
    pub fn empty_local_manifest(&self) -> Result<LocalFragmentManifest, FragmentBuildRejection> {
        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        if !self.0.vm.accepts_fragment_publication() {
            return Err(FragmentBuildRejection::VmTerminal);
        }
        self.0
            .manifest
            .begin_manifest::<Infallible>()
            .map(|builder| builder.seal())
            .map_err(FragmentBuildRejection::ManifestDomain)
    }

    /// Consume a structural proof and exact manifest into real Building state.
    ///
    /// The admitted local scanners have no descriptor positions. Safe code
    /// cannot populate `LocalFragmentManifest`, and this join also checks
    /// the exact bound manifest domain before registering storage. The
    /// structural attempt report remains with the caller and never enters this
    /// lifecycle.
    ///
    /// # Errors
    ///
    /// Consumes and retires the supplied proof and manifest when their domain
    /// binding is wrong, canonical backing validation fails, Fragment
    /// admission is closed or terminal, or generation or accounting space is
    /// exhausted.
    pub fn begin_local(
        &self,
        proof: ValidatedFragmentStorageProof,
        manifest: LocalFragmentManifest,
    ) -> Result<LocalFragmentBuilding, FragmentBuildRejection> {
        if !manifest.domain().same_domain(&self.0.manifest) {
            manifest.retire();
            return Err(FragmentBuildRejection::ManifestDomainMismatch);
        }
        if !manifest.is_empty() {
            manifest.retire();
            return Err(FragmentBuildRejection::NonEmptyManifest);
        }
        let backing_parts = match proof.into_fragment_backing() {
            Ok(parts) => parts,
            Err(error) => {
                manifest.retire();
                return Err(FragmentBuildRejection::Backing(error));
            }
        };
        let Some(backing_report) = backing_parts.retained_backing_report() else {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        };
        let backing_requested_bytes = backing_report.requested_bytes();
        let backing_requested_allocations = backing_report.requested_allocations();

        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            manifest.retire();
            return Err(FragmentBuildRejection::DomainClosed);
        }
        let generation = match self.0.vm.mint_fragment_generation() {
            Ok(generation) => FragmentOwnerGeneration(generation),
            Err(FragmentGenerationMintError::Terminal) => {
                manifest.retire();
                return Err(FragmentBuildRejection::VmTerminal);
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                manifest.retire();
                return Err(FragmentBuildRejection::GenerationExhausted);
            }
        };
        let (fragment_storage, roots) = backing_parts.into_parts();
        let root_group = RootGroup::mint(self, generation, roots);
        if !try_add(
            &self.0.counters.live_backing_requested_allocations,
            backing_requested_allocations,
        ) {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.0.counters.live_backing_requested_bytes,
            backing_requested_bytes,
        ) {
            subtract(
                &self.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        increment(&self.0.counters.live_registrations, "Fragment registration");
        increment(&self.0.counters.builds, "Fragment build");
        drop(admission_open);

        let registration = FragmentRegistration {
            domain: self.clone(),
            backing_requested_bytes,
        };
        let building = LocalFragmentBuilding {
            backing: SealedFragmentBacking {
                fragment_storage,
                root_group,
                manifest: Some(manifest),
                registration,
            },
            _thread_bound: PhantomData,
        };
        #[cfg(test)]
        // The unpublished owner now holds the manifest, structural storage,
        // and live registration. Unwind here exercises their real Drop chain.
        inject_post_join_lifecycle_fault();
        Ok(building)
    }

    /// Snapshot exact cold-path lifecycle accounting.
    #[must_use]
    pub fn lifecycle_snapshot(&self) -> FragmentLifecycleSnapshot {
        let counters = &self.0.counters;
        FragmentLifecycleSnapshot {
            builds: counters.builds.load(Ordering::Relaxed),
            seals: counters.seals.load(Ordering::Relaxed),
            seal_vm_terminal_rejections: counters
                .seal_vm_terminal_rejections
                .load(Ordering::Relaxed),
            shares: counters.shares.load(Ordering::Relaxed),
            share_vm_terminal_rejections: counters
                .share_vm_terminal_rejections
                .load(Ordering::Relaxed),
            shared_root_publications: counters.shared_root_publications.load(Ordering::Relaxed),
            shared_root_capabilities: counters.shared_root_capabilities.load(Ordering::Relaxed),
            transfers: counters.transfers.load(Ordering::Relaxed),
            admission_attempts: counters.admission_attempts.load(Ordering::Relaxed),
            admitted_candidates: counters.admitted_candidates.load(Ordering::Relaxed),
            transfer_vm_rejections: counters.transfer_vm_rejections.load(Ordering::Relaxed),
            transfer_vm_terminal_rejections: counters
                .transfer_vm_terminal_rejections
                .load(Ordering::Relaxed),
            source_vm_rejections: counters.source_vm_rejections.load(Ordering::Relaxed),
            fragment_generation_rejections: counters
                .fragment_generation_rejections
                .load(Ordering::Relaxed),
            manifest_generation_rejections: counters
                .manifest_generation_rejections
                .load(Ordering::Relaxed),
            transfer_destination_rejections: counters
                .transfer_destination_rejections
                .load(Ordering::Relaxed),
            destination_vm_rejections: counters.destination_vm_rejections.load(Ordering::Relaxed),
            destination_vm_terminal_rejections: counters
                .destination_vm_terminal_rejections
                .load(Ordering::Relaxed),
            destination_generation_rejections: counters
                .destination_generation_rejections
                .load(Ordering::Relaxed),
            destination_epoch_rejections: counters
                .destination_epoch_rejections
                .load(Ordering::Relaxed),
            retirements: counters.retirements.load(Ordering::Relaxed),
            live_registrations: counters.live_registrations.load(Ordering::Relaxed),
            live_backing_requested_bytes: counters
                .live_backing_requested_bytes
                .load(Ordering::Relaxed),
            live_backing_requested_allocations: counters
                .live_backing_requested_allocations
                .load(Ordering::Relaxed),
        }
    }

    #[cfg(test)]
    pub(super) fn fragment_heap_copy_lifecycle_snapshot(
        &self,
    ) -> FragmentHeapCopyLifecycleSnapshot {
        let counters = &self.0.counters;
        FragmentHeapCopyLifecycleSnapshot {
            admission_attempts: counters
                .heap_copy_admission_attempts
                .load(Ordering::Relaxed),
            admitted_sources: counters.heap_copy_admitted_sources.load(Ordering::Relaxed),
            domain_rejections: counters.heap_copy_domain_rejections.load(Ordering::Relaxed),
            owner_generation_rejections: counters
                .heap_copy_owner_generation_rejections
                .load(Ordering::Relaxed),
            scope_epoch_rejections: counters
                .heap_copy_scope_epoch_rejections
                .load(Ordering::Relaxed),
            destination_terminal_rejections: counters
                .heap_copy_destination_terminal_rejections
                .load(Ordering::Relaxed),
            accounting_panics: counters.heap_copy_accounting_panics.load(Ordering::Relaxed),
        }
    }
}

impl fmt::Debug for FragmentVmDomain {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FragmentVmDomain(..)")
    }
}

/// Non-cloneable VM-lifetime admission owner for one Fragment domain.
#[doc(hidden)]
#[must_use = "dropping the VM owner closes new Fragment admission"]
pub struct FragmentVmOwner {
    domain: FragmentVmDomain,
    closed: bool,
}

impl FragmentVmOwner {
    /// Bind Fragment ownership to one exact VM and manifest protocol domain.
    ///
    /// # Errors
    ///
    /// Rejects a manifest domain from another VM or a terminal VM identity.
    pub fn new(
        vm: VmIdentityDomain,
        manifest: ExternalManifestDomain,
    ) -> Result<(Self, FragmentVmDomain), FragmentBuildRejection> {
        if !manifest.belongs_to_vm(&vm) {
            return Err(FragmentBuildRejection::ManifestVmMismatch);
        }
        if !vm.accepts_fragment_publication() {
            return Err(FragmentBuildRejection::VmTerminal);
        }
        let domain = FragmentVmDomain(Arc::new(FragmentDomainState {
            vm,
            manifest,
            admission_open: Mutex::new(true),
            counters: FragmentDomainCounters::default(),
        }));
        Ok((
            Self {
                domain: domain.clone(),
                closed: false,
            },
            domain,
        ))
    }

    /// Close admission while existing owners retain normal retirement.
    pub fn close(mut self) {
        self.close_inner();
    }

    fn close_inner(&mut self) {
        if self.closed {
            return;
        }
        *self
            .domain
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = false;
        self.closed = true;
    }
}

impl Drop for FragmentVmOwner {
    fn drop(&mut self) {
        self.close_inner();
    }
}

impl fmt::Debug for FragmentVmOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FragmentVmOwner(..)")
    }
}

struct FragmentRegistration {
    domain: FragmentVmDomain,
    backing_requested_bytes: u64,
}

impl FragmentRegistration {
    fn retire(&mut self, backing_requested_allocations: u64) {
        let counters = &self.domain.0.counters;
        subtract(
            &counters.live_backing_requested_bytes,
            self.backing_requested_bytes,
            "Fragment backing accounting",
        );
        subtract(
            &counters.live_backing_requested_allocations,
            backing_requested_allocations,
            "Fragment backing allocation accounting",
        );
        subtract(&counters.live_registrations, 1, "Fragment registration");
        increment(&counters.retirements, "Fragment retirement");
    }
}

pub(super) struct SealedFragmentBacking {
    fragment_storage: FragmentBackingV1,
    root_group: RootGroup,
    manifest: Option<LocalFragmentManifest>,
    registration: FragmentRegistration,
}

impl fmt::Debug for SealedFragmentBacking {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SealedFragmentBacking")
            .field("identity", &self.identity())
            .finish_non_exhaustive()
    }
}

impl SealedFragmentBacking {
    fn domain(&self) -> &FragmentVmDomain {
        &self.registration.domain
    }

    fn vm(&self) -> &VmIdentityDomain {
        &self.registration.domain.0.vm
    }

    pub(super) fn identity(&self) -> UniqueFragmentIdentity {
        UniqueFragmentIdentity {
            fragment_generation: self.root_group.generation(),
            manifest_generation: self
                .manifest
                .as_ref()
                .expect("live Fragment backing owns its manifest")
                .generation(),
        }
    }

    #[allow(
        dead_code,
        reason = "slice 2 keeps root resolution private until a guarded projection consumer exists"
    )]
    pub(super) fn resolve_root(
        &self,
        root: &RootId,
    ) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        let location = self.root_group.location_for(root)?;
        self.fragment_storage
            .resolve_location(location)
            .ok_or(RootResolutionRejection::InvalidTarget)
    }

    pub(super) fn root_id(&self, index: usize) -> Option<RootId> {
        self.root_group.root_id(index)
    }

    pub(super) const fn retained_requested_bytes(&self) -> u64 {
        self.registration.backing_requested_bytes
    }

    pub(super) fn retained_requested_allocations(&self) -> u64 {
        self.fragment_storage
            .retained_requested_allocations()
            .saturating_add(self.root_group.retained_requested_allocations())
    }

    pub(super) const fn fragment_storage(&self) -> &FragmentBackingV1 {
        &self.fragment_storage
    }

    fn roots_fit_compact_attachment_view(&self) -> bool {
        (0..self.root_group.roots.count().get()).all(|index| {
            let Ok(index) = usize::try_from(index) else {
                return false;
            };
            let Some(root) = self.root_group.root_id(index) else {
                return false;
            };
            self.resolve_root(&root)
                .ok()
                .and_then(|resolved| resolved.compact_coordinate().ok())
                .is_some()
        })
    }

    pub(super) fn prepare_unique_attachment(
        &mut self,
    ) -> Result<(), ManifestAttachmentTransitionRejection> {
        let Some(manifest) = self.manifest.as_mut() else {
            return Err(ManifestAttachmentTransitionRejection::AlreadyAttached);
        };
        manifest.transition_standalone_to_attached()
    }

    #[cfg(test)]
    pub(super) fn manifest_is_attached(&self) -> bool {
        self.manifest
            .as_ref()
            .is_some_and(|manifest| manifest.location() == &ManifestAuthorityLocation::Attached)
    }
}

impl Drop for SealedFragmentBacking {
    fn drop(&mut self) {
        let backing_requested_allocations = self.retained_requested_allocations();
        self.registration.retire(backing_requested_allocations);
        self.manifest
            .take()
            .expect("live Fragment backing owns its manifest")
            .retire();
        #[cfg(test)]
        FRAGMENT_HEAP_COPY_RETIRE_PANIC.with(|armed| {
            if armed.replace(false) {
                panic!("injected Fragment heap-copy terminal panic");
            }
        });
    }
}

#[cfg(test)]
thread_local! {
    static FRAGMENT_HEAP_COPY_RETIRE_PANIC: Cell<bool> = const { Cell::new(false) };
    static FRAGMENT_HEAP_COPY_ADMISSION_PANIC: Cell<bool> = const { Cell::new(false) };
    static FRAGMENT_HEAP_COPY_REJECTION_PANIC: Cell<bool> = const { Cell::new(false) };
    static FRAGMENT_HEAP_COPY_TRANSFER_PANIC: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(super) fn arm_fragment_heap_copy_retire_panic_for_test() {
    FRAGMENT_HEAP_COPY_RETIRE_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(super) fn arm_fragment_heap_copy_admission_panic_for_test() {
    FRAGMENT_HEAP_COPY_ADMISSION_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(super) fn arm_fragment_heap_copy_rejection_panic_for_test() {
    FRAGMENT_HEAP_COPY_REJECTION_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(super) fn arm_fragment_heap_copy_transfer_panic_for_test() {
    FRAGMENT_HEAP_COPY_TRANSFER_PANIC.with(|armed| armed.set(true));
}

/// Private mutable Building state for the admitted local families.
///
/// This state is thread-bound and move-only. Sealing consumes it without
/// reconstructing or projecting the structural proof.
#[doc(hidden)]
#[must_use = "a Building Fragment must seal or retire"]
pub struct LocalFragmentBuilding {
    backing: SealedFragmentBacking,
    _thread_bound: PhantomData<Rc<()>>,
}

impl LocalFragmentBuilding {
    /// Consume Building state into immutable unique authority.
    ///
    /// # Errors
    ///
    /// Consumes and retires Building state if its VM terminalized before the
    /// publication linearization point.
    pub fn seal(self) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        let Self {
            backing,
            _thread_bound: _,
        } = self;
        if !backing.vm().accepts_fragment_publication() {
            increment(
                &backing.domain().0.counters.seal_vm_terminal_rejections,
                "terminal Fragment seal rejection",
            );
            return Err(FragmentBuildRejection::VmTerminal);
        }
        increment(&backing.domain().0.counters.seals, "Fragment seal");
        Ok(SealedUniqueFragment { backing })
    }

    /// Explicitly retire an unpublished Building owner.
    pub fn retire(self) {
        drop(self);
    }
}

impl fmt::Debug for LocalFragmentBuilding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalFragmentBuilding")
            .field("identity", &self.backing.identity())
            .finish_non_exhaustive()
    }
}

/// Immutable move-only `SealedUnique` Fragment authority.
#[doc(hidden)]
#[must_use = "a SealedUnique Fragment must transfer or retire"]
pub struct SealedUniqueFragment {
    backing: SealedFragmentBacking,
}

impl SealedUniqueFragment {
    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        let Self { backing } = self;
        FragmentHeapCopyTerminal::new(backing).reject_clock(rejection)
    }

    /// Consume unique authority into the private B5 heap-copy transfer kind.
    pub(super) fn into_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransferFailure> {
        let Self { backing } = self;
        let transit = FragmentHeapCopyTransit {
            backing: Some(backing),
            destination,
        };
        let backing = transit
            .backing
            .as_ref()
            .expect("a fresh heap-copy transit owns one backing");
        let transfer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            FRAGMENT_HEAP_COPY_TRANSFER_PANIC.with(|armed| {
                if armed.replace(false) {
                    panic!("injected Fragment heap-copy transfer panic");
                }
            });
            if !transit.destination.belongs_to_vm(backing.vm()) {
                increment(
                    &backing.domain().0.counters.transfer_vm_rejections,
                    "Fragment heap-copy transfer rejection",
                );
                return Err(UniqueFragmentTransferRejection::DestinationVmMismatch);
            }
            if !backing.vm().accepts_fragment_publication() {
                increment(
                    &backing.domain().0.counters.transfer_vm_terminal_rejections,
                    "terminal Fragment transfer rejection",
                );
                return Err(UniqueFragmentTransferRejection::DestinationVmTerminal);
            }
            increment(&backing.domain().0.counters.transfers, "Fragment transfer");
            Ok(())
        }));
        match transfer {
            Ok(Ok(())) => Ok(transit),
            Ok(Err(rejection)) => Err(FragmentHeapCopyTransferFailure {
                rejection: FragmentHeapCopyTransferRejection::Transfer(rejection),
                retirement_panicked: transit.retire_contained(),
            }),
            Err(payload) => {
                core::mem::forget(payload);
                Err(FragmentHeapCopyTransferFailure {
                    rejection: FragmentHeapCopyTransferRejection::AccountingPanicked,
                    retirement_panicked: transit.retire_contained(),
                })
            }
        }
    }

    /// Exact Fragment and manifest generations.
    #[must_use]
    pub fn identity(&self) -> UniqueFragmentIdentity {
        self.backing.identity()
    }

    /// Irreversibly publish this unique owner as immutable shared authority.
    ///
    /// Every fallible lifecycle check completes before the backing enters its
    /// one shared `Arc`. The resulting owner has no transfer or attachment
    /// operation. Root capabilities are published separately as one complete
    /// batch through [`SharedImmutableFragment::publish_roots`].
    ///
    /// # Errors
    ///
    /// Consumes and retires the unique owner if its VM became terminal before
    /// the shared publication boundary.
    pub fn into_shared(self) -> Result<SharedImmutableFragment, FragmentShareRejection> {
        let Self { backing } = self;
        if !backing.vm().accepts_fragment_publication() {
            increment(
                &backing.domain().0.counters.share_vm_terminal_rejections,
                "terminal Fragment share rejection",
            );
            return Err(FragmentShareRejection::VmTerminal);
        }
        increment(
            &backing.domain().0.counters.shares,
            "Fragment shared publication",
        );
        Ok(SharedImmutableFragment {
            backing: Arc::new(backing),
        })
    }

    /// Consume unique authority into one VM-local transfer.
    ///
    /// # Errors
    ///
    /// Consumes and retires the Fragment when `destination` belongs to another
    /// VM. Cross-VM movement requires a destination rebuild and lease
    /// reacquisition.
    pub fn into_transit(
        self,
        destination: FragmentAttachmentDestinationClaim,
    ) -> Result<InTransitUniqueFragment, UniqueFragmentTransferRejection> {
        let Self { backing } = self;
        if !destination.belongs_to_vm(backing.vm()) {
            increment(
                &backing.domain().0.counters.transfer_vm_rejections,
                "Fragment transfer rejection",
            );
            return Err(UniqueFragmentTransferRejection::DestinationVmMismatch);
        }
        if !backing.vm().accepts_fragment_publication() {
            increment(
                &backing.domain().0.counters.transfer_vm_terminal_rejections,
                "terminal Fragment transfer rejection",
            );
            return Err(UniqueFragmentTransferRejection::DestinationVmTerminal);
        }
        if !backing.roots_fit_compact_attachment_view() {
            return Err(UniqueFragmentTransferRejection::CompactAttachmentRootRequired);
        }
        let ticket = UniqueFragmentTransferTicket {
            source_vm: backing.vm().clone(),
            identity: backing.identity(),
            destination,
        };
        increment(&backing.domain().0.counters.transfers, "Fragment transfer");
        Ok(InTransitUniqueFragment { backing, ticket })
    }

    /// Explicitly retire a sealed unique owner.
    pub fn retire(self) {
        drop(self);
    }
}

impl fmt::Debug for SealedUniqueFragment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SealedUniqueFragment")
            .field("identity", &self.identity())
            .finish_non_exhaustive()
    }
}

/// Immutable shared authority for one exact Fragment backing.
///
/// Cloning this value is the only shared-owner retain operation. Dropping a
/// non-final clone releases only that `Arc` capability. Dropping the final
/// clone runs [`SealedFragmentBacking`] retirement once, which releases the
/// complete root group, manifest, structural backing, and registration. The
/// type exposes no transfer, attachment, mutation, or raw projection path.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "a shared Fragment owner retains backing until its final drop"]
pub struct SharedImmutableFragment {
    backing: Arc<SealedFragmentBacking>,
}

impl SharedImmutableFragment {
    /// Exact Fragment and manifest generations.
    #[must_use]
    pub fn identity(&self) -> UniqueFragmentIdentity {
        self.backing.identity()
    }

    /// Publish one exact capability for every exported root.
    ///
    /// Preparation is bounded by the retained root count and completes in a
    /// private vector. A reserve failure, invalid retained root, accounting
    /// exhaustion, or injected test fault drops every partially prepared
    /// capability before returning. The borrowed shared owner remains
    /// unchanged and authoritative. Counters advance only for the complete
    /// returned batch. The reserved vector itself becomes the returned group,
    /// so commit performs no second allocation after the checked reserve.
    ///
    /// # Errors
    ///
    /// Returns a typed rejection when storage or accounting cannot represent
    /// the complete batch, retained root qualification fails, or a test-only
    /// deterministic fault interrupts private preparation.
    pub fn publish_roots(&self) -> Result<SharedFragmentRootGroup, SharedRootPublicationRejection> {
        let root_count = usize::try_from(self.backing.root_group.roots.count().get())
            .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?;
        let root_count_u64 = u64::try_from(root_count)
            .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?;
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(root_count)
            .map_err(|_| SharedRootPublicationRejection::Storage)?;

        for index in 0..root_count {
            let root = self
                .backing
                .root_id(index)
                .ok_or(SharedRootPublicationRejection::InvalidRoot)?;
            self.backing
                .resolve_root(&root)
                .map_err(|_| SharedRootPublicationRejection::InvalidRoot)?;
            roots.push(SharedFragmentRoot {
                fragment: self.clone(),
                root,
            });
            #[cfg(test)]
            if inject_shared_root_publication_fault(roots.len()) {
                return Err(SharedRootPublicationRejection::FaultInjected);
            }
        }

        let counters = &self.backing.domain().0.counters;
        if !try_add(&counters.shared_root_capabilities, root_count_u64) {
            return Err(SharedRootPublicationRejection::AccountingOverflow);
        }
        if !try_add(&counters.shared_root_publications, 1) {
            subtract(
                &counters.shared_root_capabilities,
                root_count_u64,
                "shared Fragment root-capability accounting rollback",
            );
            return Err(SharedRootPublicationRejection::AccountingOverflow);
        }

        Ok(SharedFragmentRootGroup { roots })
    }

    #[cfg(test)]
    fn strong_count(&self) -> usize {
        Arc::strong_count(&self.backing)
    }
}

impl fmt::Debug for SharedImmutableFragment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SharedImmutableFragment")
            .field("identity", &self.identity())
            .finish_non_exhaustive()
    }
}

/// One exact shared Fragment owner paired with one opaque exported root.
///
/// The `RootId` alone retains neither domain nor backing. This capability's
/// shared owner supplies the exact backing and generation needed for private
/// resolution. Clone and drop perform only ordinary shared-owner retain and
/// release; they never inspect a term word or invoke family dispatch.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "a shared Fragment root retains its exact owner and root identity"]
pub struct SharedFragmentRoot {
    fragment: SharedImmutableFragment,
    root: RootId,
}

impl SharedFragmentRoot {
    /// Exact Fragment and manifest generations retained by this root.
    #[must_use]
    pub fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.fragment.identity()
    }

    /// Opaque root identity paired with this exact shared owner.
    #[must_use]
    pub const fn root_id(&self) -> &RootId {
        &self.root
    }

    #[allow(
        dead_code,
        reason = "shared root projection remains private until the 5b scoped facade cut"
    )]
    pub(super) fn resolve(&self) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        self.fragment.backing.resolve_root(&self.root)
    }

    #[allow(
        dead_code,
        reason = "projection is consumed only by the private persistent store precursor"
    )]
    pub(super) fn projection(
        &self,
    ) -> Result<(&FragmentBackingV1, ResolvedFragmentRoot), RootResolutionRejection> {
        let resolved = self.resolve()?;
        Ok((&self.fragment.backing.fragment_storage, resolved))
    }

    #[allow(
        dead_code,
        reason = "boxed numeric projection is the carrier prerequisite for the next persistent adapter packet"
    )]
    pub(super) fn numeric_projection(
        &self,
    ) -> Result<FragmentNumericProjection<'_>, FragmentProjectionRejection> {
        let resolved = self
            .resolve()
            .map_err(|_| FragmentProjectionRejection::MalformedObject)?;
        self.fragment
            .backing
            .fragment_storage
            .numeric_projection(resolved)
    }

    #[allow(
        dead_code,
        reason = "VM admission is consumed only by the private persistent store precursor"
    )]
    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.fragment.backing.vm().same_vm(vm)
    }

    pub(super) fn shares_backing_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.fragment.backing, &other.fragment.backing)
    }

    #[allow(
        dead_code,
        reason = "cohort admission is consumed only by the private persistent store precursor"
    )]
    pub(super) fn backing_strong_count(&self) -> usize {
        Arc::strong_count(&self.fragment.backing)
    }

    #[allow(
        dead_code,
        reason = "store accounting is consumed only by the private persistent store precursor"
    )]
    pub(super) fn retained_requested_bytes(&self) -> u64 {
        self.fragment.backing.retained_requested_bytes()
    }

    #[allow(
        dead_code,
        reason = "store accounting is consumed only by the private persistent store precursor"
    )]
    pub(super) fn retained_requested_allocations(&self) -> u64 {
        self.fragment.backing.retained_requested_allocations()
    }
}

impl fmt::Debug for SharedFragmentRoot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SharedFragmentRoot")
            .field("fragment_identity", &self.fragment_identity())
            .finish_non_exhaustive()
    }
}

/// Complete nonempty publication of one capability per exported root.
///
/// The group is move-only so a caller must deliberately clone individual
/// shared root capabilities. Consuming the group may split those capabilities;
/// each still carries the exact shared owner and opaque root identity.
#[doc(hidden)]
#[must_use = "a shared Fragment root group owns a complete published root batch"]
pub struct SharedFragmentRootGroup {
    roots: Vec<SharedFragmentRoot>,
}

impl SharedFragmentRootGroup {
    /// Number of exported root capabilities.
    #[must_use]
    pub fn len(&self) -> usize {
        self.roots.len()
    }

    /// The group is nonempty by the structural Fragment contract.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Borrow one exact shared root capability by zero-based index.
    #[must_use]
    pub fn get(&self, index: usize) -> Option<&SharedFragmentRoot> {
        self.roots.get(index)
    }

    /// Consume the complete group into its independently droppable roots.
    #[must_use]
    pub fn into_roots(self) -> Vec<SharedFragmentRoot> {
        self.roots
    }

    pub(super) fn into_selected_root(mut self, index: usize) -> Option<SharedFragmentRoot> {
        (index < self.roots.len()).then(|| self.roots.swap_remove(index))
    }

    #[cfg(test)]
    pub(super) fn replace_root_for_test(
        &mut self,
        index: usize,
        replacement: SharedFragmentRoot,
    ) -> Option<SharedFragmentRoot> {
        self.roots
            .get_mut(index)
            .map(|root| core::mem::replace(root, replacement))
    }

    #[cfg(test)]
    pub(super) fn replace_root_id_for_test(
        &mut self,
        index: usize,
        replacement: RootId,
    ) -> Option<RootId> {
        self.roots
            .get_mut(index)
            .map(|root| core::mem::replace(&mut root.root, replacement))
    }
}

impl fmt::Debug for SharedFragmentRootGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SharedFragmentRootGroup")
            .field("roots", &self.len())
            .finish_non_exhaustive()
    }
}

/// Move-only `InTransit` unique Fragment authority.
#[doc(hidden)]
#[must_use = "an InTransit Fragment must be admitted or retired"]
pub struct InTransitUniqueFragment {
    backing: SealedFragmentBacking,
    ticket: UniqueFragmentTransferTicket,
}

pub(super) struct FragmentHeapCopyTransit {
    backing: Option<SealedFragmentBacking>,
    destination: FragmentHeapCopyBinding,
}

struct FragmentHeapCopyTerminal {
    backing: Option<SealedFragmentBacking>,
}

impl FragmentHeapCopyTerminal {
    fn new(backing: SealedFragmentBacking) -> Self {
        Self {
            backing: Some(backing),
        }
    }

    fn backing(&self) -> &SealedFragmentBacking {
        self.backing
            .as_ref()
            .expect("a live heap-copy terminal owns one backing")
    }

    fn reject_clock(mut self, rejection: TermDomainClockRejection) -> FragmentHeapCopyClockFailure {
        let accounting = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            FRAGMENT_HEAP_COPY_ADMISSION_PANIC.with(|armed| {
                if armed.replace(false) {
                    panic!("injected Fragment heap-copy admission panic");
                }
            });
            let backing = self.backing();
            increment(
                &backing.domain().0.counters.admission_attempts,
                "Fragment heap-copy admission",
            );
            #[cfg(test)]
            increment(
                &backing.domain().0.counters.heap_copy_admission_attempts,
                "private Fragment heap-copy admission",
            );
            #[cfg(test)]
            record_heap_copy_clock_rejection(backing, rejection);
            let _ = rejection;
        }));
        let accounting_panicked = match accounting {
            Ok(()) => false,
            Err(payload) => {
                core::mem::forget(payload);
                true
            }
        };
        FragmentHeapCopyClockFailure {
            retirement_panicked: retire_fragment_heap_copy_backing(
                self.backing
                    .take()
                    .expect("a rejected heap-copy terminal retires one backing"),
            ),
            accounting_panicked,
        }
    }
}

impl Drop for FragmentHeapCopyTerminal {
    fn drop(&mut self) {
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_backing(backing);
        }
    }
}

const _: () = {
    const fn assert_send<T: Send>() {}
    const fn assert_sync<T: Sync>() {}
    assert_send::<FragmentHeapCopyTransit>();
    assert_sync::<FragmentHeapCopyTransit>();
};

trait AmbiguousIfFragmentHeapCopyClone<Marker> {
    fn proof() {}
}

impl<T: ?Sized> AmbiguousIfFragmentHeapCopyClone<()> for T {}

struct FragmentHeapCopyCloneMarker;

impl<T: Clone> AmbiguousIfFragmentHeapCopyClone<FragmentHeapCopyCloneMarker> for T {}

const _: () = {
    let _ = <FragmentHeapCopyTransit as AmbiguousIfFragmentHeapCopyClone<_>>::proof;
    let _ = <FragmentHeapCopySource as AmbiguousIfFragmentHeapCopyClone<_>>::proof;
};

pub(super) struct FragmentHeapCopySource {
    backing: Option<SealedFragmentBacking>,
}

pub(super) struct FragmentHeapCopyAdmissionFailure {
    pub(super) rejection: FragmentHeapCopyAdmissionRejection,
    pub(super) retirement_panicked: bool,
}

pub(super) struct FragmentHeapCopyClockFailure {
    pub(super) retirement_panicked: bool,
    pub(super) accounting_panicked: bool,
}

pub(super) struct FragmentHeapCopyTransferFailure {
    pub(super) rejection: FragmentHeapCopyTransferRejection,
    pub(super) retirement_panicked: bool,
}

pub(super) enum FragmentHeapCopyTransferRejection {
    Transfer(UniqueFragmentTransferRejection),
    AccountingPanicked,
}

impl FragmentHeapCopySource {
    fn backing(&self) -> &SealedFragmentBacking {
        self.backing
            .as_ref()
            .expect("a live heap-copy source owns one Fragment backing")
    }

    pub(super) fn storage(&self) -> &FragmentBackingV1 {
        self.backing().fragment_storage()
    }

    pub(super) fn vm(&self) -> &VmIdentityDomain {
        self.backing().vm()
    }

    pub(super) fn root_count(&self) -> usize {
        self.backing().root_group.roots.count().get() as usize
    }

    pub(super) fn retire_contained(mut self) -> bool {
        retire_fragment_heap_copy_backing(
            self.backing
                .take()
                .expect("a consumed heap-copy source retires one backing"),
        )
    }

    pub(super) fn resolve_root(
        &self,
        index: usize,
    ) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        let root = self
            .backing()
            .root_id(index)
            .ok_or(RootResolutionRejection::UnknownRoot)?;
        self.backing().resolve_root(&root)
    }
}

impl Drop for FragmentHeapCopySource {
    fn drop(&mut self) {
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_backing(backing);
        }
    }
}

impl FragmentHeapCopyTransit {
    pub(super) fn into_heap_copy_source(
        mut self,
        destination: &FragmentHeapCopyDestination,
    ) -> Result<FragmentHeapCopySource, FragmentHeapCopyAdmissionFailure> {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.validate_heap_copy_admission(destination)
        }));
        match outcome {
            Ok(Ok(())) => {}
            Ok(Err(rejection)) => return Err(self.reject(rejection)),
            Err(payload) => {
                core::mem::forget(payload);
                return Err(self.reject(FragmentHeapCopyAdmissionRejection::AccountingPanicked));
            }
        }
        let backing = self
            .backing
            .take()
            .expect("an admitted heap-copy transit owns one backing");
        Ok(FragmentHeapCopySource {
            backing: Some(backing),
        })
    }

    fn validate_heap_copy_admission(
        &self,
        destination: &FragmentHeapCopyDestination,
    ) -> Result<(), FragmentHeapCopyAdmissionRejection> {
        #[cfg(test)]
        FRAGMENT_HEAP_COPY_ADMISSION_PANIC.with(|armed| {
            if armed.replace(false) {
                panic!("injected Fragment heap-copy admission panic");
            }
        });
        let backing = self
            .backing
            .as_ref()
            .expect("a live heap-copy transit owns one backing");
        let counters = &backing.domain().0.counters;
        increment(&counters.admission_attempts, "Fragment heap-copy admission");
        #[cfg(test)]
        increment(
            &counters.heap_copy_admission_attempts,
            "private Fragment heap-copy admission",
        );
        if let Err(rejection) = destination.validate_binding(&self.destination) {
            return Err(FragmentHeapCopyAdmissionRejection::Binding(rejection));
        }
        if !destination.belongs_to_vm(backing.vm()) {
            return Err(FragmentHeapCopyAdmissionRejection::SourceVmMismatch);
        }
        if !backing.vm().accepts_fragment_publication() {
            return Err(FragmentHeapCopyAdmissionRejection::SourceVmTerminal);
        }
        if backing
            .manifest
            .as_ref()
            .is_none_or(|manifest| !manifest.is_empty())
        {
            return Err(FragmentHeapCopyAdmissionRejection::NonEmptyManifest);
        }
        increment(
            &backing.domain().0.counters.admitted_candidates,
            "Fragment heap-copy admitted source",
        );
        #[cfg(test)]
        increment(
            &backing.domain().0.counters.heap_copy_admitted_sources,
            "private Fragment heap-copy admitted source",
        );
        Ok(())
    }

    fn reject(
        mut self,
        rejection: FragmentHeapCopyAdmissionRejection,
    ) -> FragmentHeapCopyAdmissionFailure {
        #[cfg(test)]
        let rejection = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            record_heap_copy_admission_rejection(
                self.backing
                    .as_ref()
                    .expect("a rejected heap-copy transit owns one backing"),
                rejection,
            );
        })) {
            Ok(()) => rejection,
            Err(payload) => {
                core::mem::forget(payload);
                FragmentHeapCopyAdmissionRejection::AccountingPanicked
            }
        };
        FragmentHeapCopyAdmissionFailure {
            rejection,
            retirement_panicked: retire_fragment_heap_copy_backing(
                self.backing
                    .take()
                    .expect("a rejected heap-copy transit retires one backing"),
            ),
        }
    }

    pub(super) fn retire_contained(mut self) -> bool {
        retire_fragment_heap_copy_backing(
            self.backing
                .take()
                .expect("a consumed heap-copy transit retires one backing"),
        )
    }

    pub(super) fn reject_destination_clock(
        mut self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        FragmentHeapCopyTerminal::new(
            self.backing
                .take()
                .expect("a rejected heap-copy transit owns one backing"),
        )
        .reject_clock(rejection)
    }
}

#[cfg(test)]
fn record_heap_copy_admission_rejection(
    backing: &SealedFragmentBacking,
    rejection: FragmentHeapCopyAdmissionRejection,
) {
    FRAGMENT_HEAP_COPY_REJECTION_PANIC.with(|armed| {
        if armed.replace(false) {
            panic!("injected Fragment heap-copy rejection accounting panic");
        }
    });
    let counters = &backing.domain().0.counters;
    let Some((counter, name)) = (match rejection {
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::DomainMismatch,
        ) => Some((
            &counters.heap_copy_domain_rejections,
            "Fragment heap-copy domain rejection",
        )),
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::VmMismatch,
        ) => None,
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::OwnerGenerationMismatch,
        ) => Some((
            &counters.heap_copy_owner_generation_rejections,
            "Fragment heap-copy owner generation rejection",
        )),
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::ScopeEpochMismatch,
        ) => Some((
            &counters.heap_copy_scope_epoch_rejections,
            "Fragment heap-copy scope epoch rejection",
        )),
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::Closing
            | FragmentHeapCopyBindingRejection::Terminal
            | FragmentHeapCopyBindingRejection::VmTerminal,
        ) => Some((
            &counters.heap_copy_destination_terminal_rejections,
            "terminal Fragment heap-copy destination rejection",
        )),
        FragmentHeapCopyAdmissionRejection::Binding(
            FragmentHeapCopyBindingRejection::OwnerGenerationExhausted
            | FragmentHeapCopyBindingRejection::ScopeEpochExhausted,
        ) => None,
        FragmentHeapCopyAdmissionRejection::SourceVmMismatch
        | FragmentHeapCopyAdmissionRejection::SourceVmTerminal
        | FragmentHeapCopyAdmissionRejection::NonEmptyManifest => None,
        FragmentHeapCopyAdmissionRejection::AccountingPanicked => Some((
            &counters.heap_copy_accounting_panics,
            "Fragment heap-copy admission panic",
        )),
    }) else {
        return;
    };
    increment(counter, name);
}

#[cfg(test)]
fn record_heap_copy_clock_rejection(
    backing: &SealedFragmentBacking,
    rejection: TermDomainClockRejection,
) {
    let counters = &backing.domain().0.counters;
    let Some((counter, name)) = (match rejection {
        TermDomainClockRejection::DomainMismatch => Some((
            &counters.heap_copy_domain_rejections,
            "Fragment heap-copy domain rejection",
        )),
        TermDomainClockRejection::Closing
        | TermDomainClockRejection::Terminal
        | TermDomainClockRejection::VmIdentityTerminal => Some((
            &counters.heap_copy_destination_terminal_rejections,
            "terminal Fragment heap-copy destination rejection",
        )),
        TermDomainClockRejection::RegionOwnerGenerationExhausted
        | TermDomainClockRejection::TermScopeEpochExhausted => None,
    }) else {
        return;
    };
    increment(counter, name);
}

impl Drop for FragmentHeapCopyTransit {
    fn drop(&mut self) {
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_backing(backing);
        }
    }
}

fn retire_fragment_heap_copy_backing(backing: SealedFragmentBacking) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(backing))) {
        Ok(()) => false,
        Err(payload) => {
            core::mem::forget(payload);
            true
        }
    }
}

impl InTransitUniqueFragment {
    /// Clone the non-authoritative metadata delivered beside this owner.
    #[must_use]
    pub fn ticket(&self) -> UniqueFragmentTransferTicket {
        self.ticket.clone()
    }

    /// Consume transfer authority through destination admission.
    ///
    /// Success does not attach storage. It only proves that the presented
    /// metadata still agrees with this owner and observed destination claim.
    /// A later RegionSet installation must consume the result and atomically
    /// revalidate live destination generation and epoch, closing the TOCTOU
    /// window that this metadata-only step cannot close.
    ///
    /// # Errors
    ///
    /// Consumes and retires the in-transit owner when any source, Fragment,
    /// manifest, intended-destination, or observed-destination identity field
    /// differs.
    pub fn admit(
        self,
        presented: UniqueFragmentTransferTicket,
        observed: FragmentAttachmentDestinationClaim,
    ) -> Result<UniqueAttachmentCandidate, UniqueFragmentAdmissionRejection> {
        let Self { backing, ticket } = self;
        increment(
            &backing.domain().0.counters.admission_attempts,
            "Fragment admission",
        );

        let rejection = if !presented.source_vm.same_vm(backing.vm())
            || !presented.source_vm.same_vm(&ticket.source_vm)
        {
            Some(UniqueFragmentAdmissionRejection::SourceVmMismatch)
        } else if presented.identity.fragment_generation != backing.root_group.generation()
            || presented.identity.fragment_generation != ticket.identity.fragment_generation
        {
            Some(UniqueFragmentAdmissionRejection::FragmentGenerationMismatch)
        } else if presented.identity.manifest_generation != backing.identity().manifest_generation
            || presented.identity.manifest_generation != ticket.identity.manifest_generation
        {
            Some(UniqueFragmentAdmissionRejection::ManifestGenerationMismatch)
        } else if !presented.destination.same_claim(&ticket.destination) {
            Some(UniqueFragmentAdmissionRejection::TransferDestinationMismatch)
        } else if !observed.belongs_to_vm(backing.vm()) {
            Some(UniqueFragmentAdmissionRejection::DestinationVmMismatch)
        } else if !backing.vm().accepts_fragment_publication() {
            Some(UniqueFragmentAdmissionRejection::DestinationVmTerminal)
        } else if observed.generation() != presented.destination.generation() {
            Some(UniqueFragmentAdmissionRejection::DestinationGenerationMismatch)
        } else if observed.epoch() != presented.destination.epoch() {
            Some(UniqueFragmentAdmissionRejection::DestinationEpochMismatch)
        } else {
            None
        };

        if let Some(rejection) = rejection {
            let counters = &backing.domain().0.counters;
            match rejection {
                UniqueFragmentAdmissionRejection::SourceVmMismatch => {
                    increment(&counters.source_vm_rejections, "source VM rejection");
                }
                UniqueFragmentAdmissionRejection::FragmentGenerationMismatch => {
                    increment(
                        &counters.fragment_generation_rejections,
                        "Fragment generation rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::ManifestGenerationMismatch => {
                    increment(
                        &counters.manifest_generation_rejections,
                        "manifest generation rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::TransferDestinationMismatch => {
                    increment(
                        &counters.transfer_destination_rejections,
                        "transfer destination rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::DestinationVmMismatch => {
                    increment(
                        &counters.destination_vm_rejections,
                        "destination VM rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::DestinationVmTerminal => {
                    increment(
                        &counters.destination_vm_terminal_rejections,
                        "terminal destination VM rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::DestinationGenerationMismatch => {
                    increment(
                        &counters.destination_generation_rejections,
                        "destination generation rejection",
                    );
                }
                UniqueFragmentAdmissionRejection::DestinationEpochMismatch => {
                    increment(
                        &counters.destination_epoch_rejections,
                        "destination epoch rejection",
                    );
                }
            }
            return Err(rejection);
        }

        increment(
            &backing.domain().0.counters.admitted_candidates,
            "Fragment admitted candidate",
        );
        Ok(UniqueAttachmentCandidate {
            backing,
            ticket: presented,
        })
    }

    /// Explicitly retire an in-transit owner.
    pub fn retire(self) {
        drop(self);
    }
}

impl fmt::Debug for InTransitUniqueFragment {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("InTransitUniqueFragment")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

/// Destination-admitted unique owner awaiting atomic RegionSet installation.
///
/// This is deliberately not `AttachedUnique`. It reserves no owner slot,
/// exposes no root or word projection, and cannot integrate. Dropping or
/// explicitly retiring it releases the backing, manifest, and registration.
#[doc(hidden)]
#[must_use = "a unique attachment candidate must install later or retire"]
pub struct UniqueAttachmentCandidate {
    backing: SealedFragmentBacking,
    ticket: UniqueFragmentTransferTicket,
}

impl UniqueAttachmentCandidate {
    /// Exact Fragment and manifest generations admitted for later install.
    #[must_use]
    pub fn identity(&self) -> UniqueFragmentIdentity {
        self.backing.identity()
    }

    /// Destination generation that a later RegionSet install must revalidate.
    #[must_use]
    pub const fn destination_generation(&self) -> RegionOwnerGeneration {
        self.ticket.destination.generation()
    }

    /// Destination epoch that a later RegionSet install must revalidate.
    #[must_use]
    pub const fn destination_epoch(&self) -> TermScopeEpoch {
        self.ticket.destination.epoch()
    }

    pub(super) const fn destination_publication(&self) -> &PublicationTargetClaim {
        &self.ticket.destination.publication
    }

    pub(super) fn into_backing(self) -> SealedFragmentBacking {
        self.backing
    }

    /// Explicitly retire this pre-install candidate.
    pub fn retire(self) {
        drop(self);
    }
}

impl fmt::Debug for UniqueAttachmentCandidate {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("UniqueAttachmentCandidate")
            .field("identity", &self.identity())
            .field("destination_generation", &self.destination_generation())
            .field("destination_epoch", &self.destination_epoch())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::{Arc, Weak};

    use proptest::prelude::*;

    use super::super::structural_fragment::FragmentNumericProjection;
    use super::super::term_domain::{PublicationTargetMarker, SchedulerTermLease, TermDomainOwner};
    use crate::external_manifest::ExternalManifestVmOwner;
    use crate::{
        FragmentBigIntSign, FragmentObjectShape, FragmentRootLocation, FragmentRootShape,
        FragmentStorageSealCandidate, ObjectKind, SegmentId, StructuralFragmentSegment,
        VmIdentityRuntimeOwner, WordCount, WordOffset, execution_word_proof,
    };

    use super::*;

    fn nonzero(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("test value is nonzero")
    }

    struct TestPublicationDomain {
        runtime_owner: Option<VmIdentityRuntimeOwner>,
        _term_owner: TermDomainOwner,
        lease: SchedulerTermLease,
    }

    impl TestPublicationDomain {
        fn new(vm: VmIdentityDomain) -> Self {
            let runtime_owner = VmIdentityRuntimeOwner::new(vm);
            let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            Self {
                runtime_owner: Some(runtime_owner),
                _term_owner: term_owner,
                lease,
            }
        }

        fn target(&self) -> TestPublicationTarget {
            let marker = self.lease.mint_publication_target_marker().unwrap();
            let claim = FragmentAttachmentDestinationClaim::from_publication_target(
                marker.claim(&self.lease).unwrap(),
            );
            TestPublicationTarget { marker, claim }
        }

        fn terminalize_vm_identity(&mut self) {
            drop(
                self.runtime_owner
                    .take()
                    .expect("test VM identity is still owned"),
            );
        }
    }

    struct TestPublicationTarget {
        marker: PublicationTargetMarker,
        claim: FragmentAttachmentDestinationClaim,
    }

    impl TestPublicationTarget {
        fn claim(&self) -> FragmentAttachmentDestinationClaim {
            self.claim.clone()
        }

        fn advance_scope_epoch(&mut self, domain: &TestPublicationDomain) {
            self.marker.advance_scope_epoch(&domain.lease).unwrap();
            self.claim = FragmentAttachmentDestinationClaim::from_publication_target(
                self.marker.claim(&domain.lease).unwrap(),
            );
        }
    }

    fn structural_proof() -> (
        ValidatedFragmentStorageProof,
        StructuralFragmentSealReport,
        Weak<()>,
    ) {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let words = vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()];
        let starts = vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)];
        let segment: StructuralFragmentSegment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(1).unwrap(),
            words,
            starts,
        );
        let root: FragmentRootLocation =
            proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        let mut candidate: FragmentStorageSealCandidate =
            proof.fragment_storage_seal_candidate(vec![segment], vec![root]);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (proof, report) = candidate.seal().unwrap().into_parts();
        (proof, report, weak)
    }

    fn multi_root_structural_proof() -> (
        ValidatedFragmentStorageProof,
        StructuralFragmentSealReport,
        Weak<()>,
    ) {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let tuple_offset = WordOffset::new(0).unwrap();
        let cons_offset = WordOffset::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 0).unwrap(),
            proof.fragment_nil(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
            proof.fragment_object_start(cons_offset, FragmentObjectShape::Cons),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(3).unwrap(),
            words,
            starts,
        );
        let roots = vec![
            proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, tuple_offset),
            proof.fragment_root_location(FragmentRootShape::Cons, segment_id, cons_offset),
        ];
        let mut candidate = proof.fragment_storage_seal_candidate(vec![segment], roots);
        let drop_probe = Arc::new(());
        let weak = Arc::downgrade(&drop_probe);
        candidate.install_drop_probe(drop_probe);
        let (proof, report) = candidate.seal().unwrap().into_parts();
        (proof, report, weak)
    }

    fn protocol(
        vm: VmIdentityDomain,
    ) -> (
        ExternalManifestVmOwner,
        ExternalManifestDomain,
        FragmentVmOwner,
        FragmentVmDomain,
    ) {
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
        (
            manifest_owner,
            manifest_domain,
            fragment_owner,
            fragment_domain,
        )
    }

    fn sealed(domain: &FragmentVmDomain) -> (SealedUniqueFragment, Weak<()>) {
        let (proof, _report, weak) = structural_proof();
        let manifest = domain.empty_local_manifest().unwrap();
        let building = domain.begin_local(proof, manifest).unwrap();
        (building.seal().unwrap(), weak)
    }

    fn transit(
        domain: &FragmentVmDomain,
        target: &TestPublicationTarget,
    ) -> (
        InTransitUniqueFragment,
        UniqueFragmentTransferTicket,
        FragmentAttachmentDestinationClaim,
        Weak<()>,
    ) {
        let (sealed, weak) = sealed(domain);
        let destination = target.claim();
        let transit = sealed.into_transit(destination.clone()).unwrap();
        let ticket = transit.ticket();
        (transit, ticket, destination, weak)
    }

    #[test]
    fn fragment_root_group_resolves_after_owner_moves_and_retires_as_one_unit() {
        fn assert_durable_root<T: Clone + Send + Sync>() {}
        fn assert_transferable_group<T: Send + Sync>() {}
        fn move_owner(owner: SealedUniqueFragment) -> SealedUniqueFragment {
            owner
        }

        assert_durable_root::<RootId>();
        assert_transferable_group::<RootGroup>();
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, report, weak) = multi_root_structural_proof();
        assert_eq!(report.payload_words_copied, 0);
        assert_eq!(report.references_swizzled, 0);
        assert_eq!(report.root_count, 2);
        let expected_bytes = proof.retained_requested_bytes().unwrap();
        let expected_allocations = proof.retained_requested_allocations().unwrap();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let sealed = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap();
        assert_eq!(sealed.backing.root_group.roots.count().get(), 2);
        let boxed_id = sealed.backing.root_group.root_id(0).unwrap();
        let cons_id = sealed.backing.root_group.root_id(1).unwrap();

        let sealed = move_owner(sealed);
        let boxed = sealed.backing.resolve_root(&boxed_id).unwrap();
        assert_eq!(boxed.compact_coordinate().unwrap(), 0);
        assert_eq!(boxed.shape(), FragmentObjectShape::Tuple);
        let cons = sealed.backing.resolve_root(&cons_id).unwrap();
        assert_eq!(cons.compact_coordinate().unwrap(), 1);
        assert_eq!(cons.shape(), FragmentObjectShape::Cons);
        assert_eq!(
            fragment_domain
                .lifecycle_snapshot()
                .live_backing_requested_bytes,
            expected_bytes
        );
        assert_eq!(
            fragment_domain
                .lifecycle_snapshot()
                .live_backing_requested_allocations,
            expected_allocations
        );
        assert!(weak.upgrade().is_some());

        sealed.retire();
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_backing_requested_bytes, 0);
        assert_eq!(snapshot.live_backing_requested_allocations, 0);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.retirements, 1);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
        assert!(weak.upgrade().is_none());
        assert!(boxed_id.domain.upgrade().is_some());
        assert!(cons_id.domain.upgrade().is_some());
    }

    #[test]
    fn root_identity_rejects_wrong_groups_and_internal_forgery_before_projection() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (first, _) = sealed(&fragment_domain);
        let (second, _) = sealed(&fragment_domain);
        let mut first_root = first.backing.root_group.root_id(0).unwrap();
        first_root.ordinal = NonZeroU32::new(u32::MAX).unwrap();
        assert_eq!(
            second.backing.resolve_root(&first_root),
            Err(RootResolutionRejection::GenerationMismatch)
        );

        let other_vm = VmIdentityDomain::new();
        let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
        let (other, _) = sealed(&other_domain);
        assert_eq!(
            first.identity().fragment_generation(),
            other.identity().fragment_generation()
        );
        let mut other_root = other.backing.root_group.root_id(0).unwrap();
        other_root.ordinal = NonZeroU32::new(u32::MAX).unwrap();
        assert_eq!(
            first.backing.resolve_root(&other_root),
            Err(RootResolutionRejection::DomainMismatch)
        );

        let mut forged_ordinal = first.backing.root_group.root_id(0).unwrap();
        forged_ordinal.ordinal = NonZeroU32::new(2).unwrap();
        assert_eq!(
            first.backing.resolve_root(&forged_ordinal),
            Err(RootResolutionRejection::UnknownRoot)
        );

        first.retire();
        second.retire();
        other.retire();
    }

    #[test]
    fn retained_resolution_rechecks_exact_start_and_shape() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, _report, _) = multi_root_structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let mut sealed = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap();
        let root = sealed.backing.root_group.root_id(0).unwrap();
        let forged = execution_word_proof().fragment_root_location(
            FragmentRootShape::Boxed,
            SegmentId::new(1).unwrap(),
            WordOffset::new(1).unwrap(),
        );
        sealed
            .backing
            .root_group
            .roots
            .replace_location(NonZeroU32::new(1).unwrap(), forged)
            .unwrap();
        assert_eq!(
            sealed.backing.resolve_root(&root),
            Err(RootResolutionRejection::InvalidTarget)
        );
        sealed.retire();
    }

    #[test]
    fn stale_root_id_keeps_neither_domain_state_nor_backing_alive() {
        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain, fragment_owner, fragment_domain) = protocol(vm);
        let (sealed, backing_probe) = sealed(&fragment_domain);
        let stale = sealed.backing.root_group.root_id(0).unwrap();
        let domain_probe = stale.domain.clone();

        sealed.retire();
        drop(fragment_domain);
        drop(fragment_owner);
        drop(manifest_domain);
        drop(manifest_owner);

        assert!(backing_probe.upgrade().is_none());
        assert!(domain_probe.upgrade().is_none());
        assert!(stale.domain.upgrade().is_none());
    }

    #[test]
    fn full_locus_shared_lifecycle_does_not_depend_on_compact_attachment_view() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let word_proof = execution_word_proof();
        let mut segments = Vec::new();
        let mut roots = Vec::new();
        for raw_id in 1..=513 {
            let segment_id = SegmentId::new(raw_id).unwrap();
            let offset = WordOffset::new(0).unwrap();
            segments.push(word_proof.structural_fragment_segment(
                segment_id,
                WordCount::new(1).unwrap(),
                vec![word_proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
                vec![word_proof.fragment_object_start(offset, FragmentObjectShape::Tuple)],
            ));
            roots.push(word_proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                offset,
            ));
        }
        let mut candidate = word_proof.fragment_storage_seal_candidate(segments, roots);
        let probe = Arc::new(());
        let weak = Arc::downgrade(&probe);
        candidate.install_drop_probe(probe);
        let (proof, report) = candidate.seal().unwrap().into_parts();
        assert_eq!(report.segments_checked, 513);
        assert_eq!(report.roots_checked, 513);
        let manifest = fragment_domain.empty_local_manifest().unwrap();

        let shared = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let roots = shared.publish_roots().unwrap();
        let far = roots.get(512).unwrap().resolve().unwrap();
        assert_eq!(far.segment(), 513);
        assert_eq!(far.word_offset(), 0);
        assert_eq!(far.shape(), FragmentObjectShape::Tuple);
        assert_eq!(
            far.compact_coordinate(),
            Err(FragmentProjectionRejection::CoordinateOutsideBacking)
        );
        assert!(weak.upgrade().is_some());
        assert_eq!(fragment_domain.lifecycle_snapshot().builds, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().seals, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().shares, 1);
        drop(roots);
        drop(shared);
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn full_locus_unique_owner_rejects_only_the_compact_5c_transfer_view() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let publication_domain = TestPublicationDomain::new(vm);
        let target = publication_domain.target();
        let proof = execution_word_proof();
        let mut segments = Vec::new();
        let mut roots = Vec::new();
        for raw_id in 1..=513 {
            let segment_id = SegmentId::new(raw_id).unwrap();
            let offset = WordOffset::new(0).unwrap();
            segments.push(proof.structural_fragment_segment(
                segment_id,
                WordCount::new(1).unwrap(),
                vec![proof.fragment_header(ObjectKind::Tuple, 0).unwrap()],
                vec![proof.fragment_object_start(offset, FragmentObjectShape::Tuple)],
            ));
            roots.push(proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset));
        }
        let storage = proof
            .fragment_storage_seal_candidate(segments, roots)
            .seal()
            .unwrap()
            .into_parts()
            .0;
        let sealed = fragment_domain
            .begin_local(storage, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        assert_eq!(
            sealed.into_transit(target.claim()).unwrap_err(),
            UniqueFragmentTransferRejection::CompactAttachmentRootRequired
        );
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn boxed_numerics_use_the_existing_shared_owner_and_final_terminal() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Float, 1).unwrap(),
            proof.fragment_float_payload(-0.0).unwrap(),
            proof.fragment_header(ObjectKind::BigInt, 3).unwrap(),
            proof.fragment_bigint_sign(FragmentBigIntSign::Negative),
            proof.fragment_bigint_limb(9),
            proof.fragment_bigint_limb(1),
        ];
        let starts = vec![
            proof.fragment_object_start(WordOffset::new(0).unwrap(), FragmentObjectShape::Float),
            proof.fragment_object_start(WordOffset::new(2).unwrap(), FragmentObjectShape::BigInt),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(u64::try_from(words.len()).unwrap()).unwrap(),
            words,
            starts,
        );
        let roots = vec![
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(0).unwrap(),
            ),
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(2).unwrap(),
            ),
        ];
        let (storage, report) = proof
            .fragment_storage_seal_candidate(vec![segment], roots)
            .seal()
            .unwrap()
            .into_parts();
        assert_eq!(report.objects_indexed, 2);
        assert_eq!(report.fields_decoded, 0);
        assert_eq!(report.local_edges_validated, 0);

        let shared = fragment_domain
            .begin_local(storage, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let roots = shared.publish_roots().unwrap();
        match roots.get(0).unwrap().numeric_projection().unwrap() {
            FragmentNumericProjection::FloatBits(bits) => {
                assert_eq!(bits, (-0.0_f64).to_bits());
            }
            FragmentNumericProjection::BigInt { .. } => panic!("expected float root"),
        }
        match roots.get(1).unwrap().numeric_projection().unwrap() {
            FragmentNumericProjection::BigInt { sign, limbs } => {
                assert_eq!(sign, FragmentBigIntSign::Negative);
                assert_eq!(limbs.len(), 2);
                assert_eq!(limbs.get(0), Some(9));
                assert_eq!(limbs.get(1), Some(1));
            }
            FragmentNumericProjection::FloatBits(_) => panic!("expected bignum root"),
        }
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
        drop(roots);
        drop(shared);
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn unique_path_retires_storage_manifest_and_registration_exactly_once() {
        fn assert_transfer_state<T: Send + Sync>() {}
        assert_transfer_state::<SealedUniqueFragment>();
        assert_transfer_state::<InTransitUniqueFragment>();
        assert_transfer_state::<UniqueAttachmentCandidate>();

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let publication_domain = TestPublicationDomain::new(vm);
        let target = publication_domain.target();
        let (proof, backing_requested_bytes, backing_requested_allocations, weak) = {
            let (proof, report, weak) = structural_proof();
            assert_eq!(std::mem::size_of_val(&report), 592);
            assert_eq!(report.payload_words_copied, 0);
            assert_eq!(report.references_swizzled, 0);
            let backing_requested_bytes = proof.retained_requested_bytes().unwrap();
            let backing_requested_allocations = proof.retained_requested_allocations().unwrap();
            (
                proof,
                backing_requested_bytes,
                backing_requested_allocations,
                weak,
            )
        };
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        assert!(manifest.is_empty());
        let manifest_generation = manifest.generation();

        let building = fragment_domain.begin_local(proof, manifest).unwrap();
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.builds, 1);
        assert_eq!(snapshot.live_registrations, 1);
        assert_eq!(
            snapshot.live_backing_requested_bytes,
            backing_requested_bytes
        );
        assert_eq!(
            snapshot.live_backing_requested_allocations,
            backing_requested_allocations
        );
        assert!(weak.upgrade().is_some());

        let sealed = building.seal().unwrap();
        assert_eq!(sealed.identity().manifest_generation(), manifest_generation);
        let destination = target.claim();
        let expected_generation = destination.generation();
        let expected_epoch = destination.epoch();
        let transit = sealed.into_transit(destination.clone()).unwrap();
        let ticket = transit.ticket();
        let admitted = transit.admit(ticket, destination).unwrap();
        assert_eq!(admitted.destination_generation(), expected_generation);
        assert_eq!(admitted.destination_epoch(), expected_epoch);

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.seals, 1);
        assert_eq!(snapshot.transfers, 1);
        assert_eq!(snapshot.admission_attempts, 1);
        assert_eq!(snapshot.admitted_candidates, 1);
        assert_eq!(snapshot.retirements, 0);
        assert_eq!(snapshot.live_registrations, 1);
        admitted.retire();

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.retirements, 1);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_backing_requested_bytes, 0);
        assert_eq!(snapshot.live_backing_requested_allocations, 0);
        assert!(weak.upgrade().is_none());
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.retired_manifests, 1);
        assert_eq!(conservation.acquired.total(), 0);
        assert_eq!(conservation.released.total(), 0);
        assert!(conservation.conserves());
        assert!(conservation.is_fully_released());
    }

    #[test]
    fn shared_root_capabilities_preserve_exact_owner_and_root_identity() {
        fn assert_shared<T: Clone + Send + Sync>() {}
        fn assert_group<T: Send + Sync>() {}

        assert_shared::<SharedImmutableFragment>();
        assert_shared::<SharedFragmentRoot>();
        assert_group::<SharedFragmentRootGroup>();

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, report, weak) = multi_root_structural_proof();
        assert_eq!(report.root_count, 2);
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let sealed = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap();
        let identity = sealed.identity();

        let shared = sealed.into_shared().unwrap();
        assert_eq!(shared.identity(), identity);
        assert_eq!(shared.strong_count(), 1);
        let roots = shared.publish_roots().unwrap();
        assert_eq!(roots.len(), 2);
        assert!(!roots.is_empty());
        assert_eq!(shared.strong_count(), 3);

        let boxed = roots.get(0).unwrap();
        assert_eq!(boxed.fragment_identity(), identity);
        assert!(Arc::ptr_eq(&boxed.fragment.backing, &shared.backing));
        assert!(Weak::ptr_eq(
            &boxed.root.domain,
            &shared.backing.root_group.domain
        ));
        assert_eq!(boxed.root.ordinal.get(), 1);
        assert_eq!(boxed.resolve().unwrap().compact_coordinate().unwrap(), 0);
        assert_eq!(boxed.resolve().unwrap().shape(), FragmentObjectShape::Tuple);
        let cons = roots.get(1).unwrap();
        assert_eq!(cons.fragment_identity(), identity);
        assert!(Arc::ptr_eq(&cons.fragment.backing, &shared.backing));
        assert!(Weak::ptr_eq(
            &cons.root.domain,
            &shared.backing.root_group.domain
        ));
        assert_eq!(cons.root.ordinal.get(), 2);
        assert_eq!(cons.resolve().unwrap().compact_coordinate().unwrap(), 1);
        assert_eq!(cons.resolve().unwrap().shape(), FragmentObjectShape::Cons);

        let boxed_clone = boxed.clone();
        assert_eq!(shared.strong_count(), 4);
        assert_eq!(
            boxed_clone.root_id().generation,
            identity.fragment_generation()
        );
        drop(boxed_clone);
        assert_eq!(shared.strong_count(), 3);
        drop(roots);
        assert_eq!(shared.strong_count(), 1);
        assert!(weak.upgrade().is_some());
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 0);

        drop(shared);
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn fragment_shared_miri_partial_publication_and_final_drop_are_exact() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, _report, weak) = multi_root_structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let shared = fragment_domain
            .begin_local(proof, manifest)
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        assert_eq!(shared.strong_count(), 1);

        arm_shared_root_publication_fault_after(1);
        assert_eq!(
            shared.publish_roots().unwrap_err(),
            SharedRootPublicationRejection::FaultInjected
        );
        assert_eq!(shared.strong_count(), 1);
        let after_fault = fragment_domain.lifecycle_snapshot();
        assert_eq!(after_fault.shares, 1);
        assert_eq!(after_fault.shared_root_publications, 0);
        assert_eq!(after_fault.shared_root_capabilities, 0);
        assert_eq!(after_fault.live_registrations, 1);
        assert_eq!(after_fault.retirements, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 0);
        assert!(weak.upgrade().is_some());

        let roots = shared.publish_roots().unwrap();
        let mut roots = roots.into_roots();
        assert_eq!(roots.len(), 2);
        let final_root = roots[0].clone();
        assert_eq!(shared.strong_count(), 4);
        drop(shared);
        assert_eq!(final_root.fragment.strong_count(), 3);
        roots.clear();
        assert_eq!(final_root.fragment.strong_count(), 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 0);

        // Holding the admission mutex across final release proves that the
        // final backing and manifest Drop chain invokes no callback under, or
        // attempts to reacquire, that internal lock. The local manifest
        // is statically empty, so no carrier callback exists on this path.
        let admission = fragment_domain
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(final_root);
        drop(admission);

        let final_snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(final_snapshot.shares, 1);
        assert_eq!(final_snapshot.shared_root_publications, 1);
        assert_eq!(final_snapshot.shared_root_capabilities, 2);
        assert_eq!(final_snapshot.live_registrations, 0);
        assert_eq!(final_snapshot.retirements, 1);
        assert!(weak.upgrade().is_none());
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.retired_manifests, 1);
        assert_eq!(conservation.acquired.total(), 0);
        assert_eq!(conservation.released.total(), 0);
        assert!(conservation.is_fully_released());
    }

    #[test]
    fn fragment_shared_miri_accounting_exhaustion_rolls_back_root_batch() {
        for exhaust_publications in [false, true] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
            let (proof, _report, weak) = multi_root_structural_proof();
            let manifest = fragment_domain.empty_local_manifest().unwrap();
            let shared = fragment_domain
                .begin_local(proof, manifest)
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let counters = &fragment_domain.0.counters;
            if exhaust_publications {
                counters
                    .shared_root_publications
                    .store(u64::MAX, Ordering::Relaxed);
            } else {
                counters
                    .shared_root_capabilities
                    .store(u64::MAX, Ordering::Relaxed);
            }

            assert_eq!(
                shared.publish_roots().unwrap_err(),
                SharedRootPublicationRejection::AccountingOverflow
            );
            assert_eq!(shared.strong_count(), 1);
            assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 1);
            assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 0);
            if exhaust_publications {
                assert_eq!(
                    fragment_domain
                        .lifecycle_snapshot()
                        .shared_root_capabilities,
                    0
                );
                counters
                    .shared_root_publications
                    .store(0, Ordering::Relaxed);
            } else {
                assert_eq!(
                    fragment_domain
                        .lifecycle_snapshot()
                        .shared_root_publications,
                    0
                );
                counters
                    .shared_root_capabilities
                    .store(0, Ordering::Relaxed);
            }

            drop(shared);
            assert!(weak.upgrade().is_none());
            assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
            assert_eq!(manifest_domain.conservation().retired_manifests, 1);
        }
    }

    #[test]
    fn post_join_unwind_retires_storage_manifest_and_registration_exactly_once() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        assert_eq!(
            fragment_domain.lifecycle_snapshot(),
            FragmentLifecycleSnapshot::default()
        );
        assert_eq!(manifest_domain.conservation(), Default::default());

        let (proof, weak) = {
            let (proof, report, weak) = structural_proof();
            assert_eq!(std::mem::size_of_val(&report), 592);
            (proof, weak)
        };
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        assert!(weak.upgrade().is_some());

        arm_post_join_lifecycle_fault();
        let unwind = catch_unwind(AssertUnwindSafe(|| {
            let _building = fragment_domain
                .begin_local(proof, manifest)
                .expect("valid owner join reaches the armed fault");
        }));
        assert!(unwind.is_err());

        let expected_lifecycle = FragmentLifecycleSnapshot {
            builds: 1,
            retirements: 1,
            ..FragmentLifecycleSnapshot::default()
        };
        assert_eq!(fragment_domain.lifecycle_snapshot(), expected_lifecycle);
        assert!(weak.upgrade().is_none());
        let expected_manifest = crate::external_manifest::ManifestConservation {
            retired_manifests: 1,
            ..Default::default()
        };
        assert_eq!(manifest_domain.conservation(), expected_manifest);
        assert!(manifest_domain.conservation().conserves());
        assert!(manifest_domain.conservation().is_fully_released());

        // No Fragment or manifest owner remains after unwind, so later
        // observations must not record a second terminal action.
        assert_eq!(fragment_domain.lifecycle_snapshot(), expected_lifecycle);
        assert_eq!(manifest_domain.conservation(), expected_manifest);
    }

    #[test]
    fn protocol_handles_and_telemetry_are_fixed_without_a_live_registry() {
        assert_eq!(
            std::mem::size_of::<FragmentVmDomain>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(
            std::mem::size_of::<FragmentOwnerGeneration>(),
            std::mem::size_of::<u64>()
        );
        assert_eq!(
            std::mem::size_of::<SharedImmutableFragment>(),
            std::mem::size_of::<usize>()
        );
        assert_eq!(std::mem::size_of::<SharedFragmentRoot>(), 32);
        assert_eq!(std::mem::size_of::<SharedFragmentRootGroup>(), 24);
        assert_eq!(
            std::mem::size_of::<FragmentDomainCounters>(),
            (24 + 7) * std::mem::size_of::<AtomicU64>(),
            "ordinary builds erase the seven cfg(test) heap-copy subtype counters"
        );
    }

    #[test]
    fn exact_manifest_domain_and_vm_binding_reject_before_registration() {
        let vm = VmIdentityDomain::new();
        let (_first_owner, first_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_second_owner, second_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm.clone(), first_manifest).unwrap();
        let foreign_empty = second_manifest
            .begin_manifest::<Infallible>()
            .unwrap()
            .seal();
        let (proof, _report, weak) = structural_proof();
        assert_eq!(
            fragment_domain
                .begin_local(proof, foreign_empty)
                .unwrap_err(),
            FragmentBuildRejection::ManifestDomainMismatch
        );
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(second_manifest.conservation().retired_manifests, 1);

        let other_vm = VmIdentityDomain::new();
        assert_eq!(
            FragmentVmOwner::new(other_vm, second_manifest).unwrap_err(),
            FragmentBuildRejection::ManifestVmMismatch
        );
    }

    #[test]
    fn vm_wide_generations_do_not_collide_across_fragment_protocol_domains() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_manifest_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
        let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm, manifest_b).unwrap();
        let (sealed_a, _) = sealed(&domain_a);
        let (sealed_b, _) = sealed(&domain_b);
        assert_ne!(
            sealed_a.identity().fragment_generation(),
            sealed_b.identity().fragment_generation()
        );
        sealed_a.retire();
        sealed_b.retire();
        assert_eq!(domain_a.lifecycle_snapshot().retirements, 1);
        assert_eq!(domain_b.lifecycle_snapshot().retirements, 1);
    }

    #[test]
    fn concurrent_builders_mint_distinct_generations_without_a_registry() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _, _fragment_owner, fragment_domain) = protocol(vm);
        let handles = (0..8)
            .map(|_| {
                let domain = fragment_domain.clone();
                std::thread::spawn(move || {
                    let (proof, _report, weak) = structural_proof();
                    let manifest = domain.empty_local_manifest().unwrap();
                    let sealed = domain.begin_local(proof, manifest).unwrap().seal().unwrap();
                    (sealed, weak)
                })
            })
            .collect::<Vec<_>>();
        let sealed = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        let generations = sealed
            .iter()
            .map(|(sealed, _)| sealed.identity().fragment_generation())
            .collect::<HashSet<_>>();
        assert_eq!(generations.len(), sealed.len());
        assert_eq!(
            fragment_domain.lifecycle_snapshot().live_registrations,
            u64::try_from(sealed.len()).unwrap()
        );
        for (sealed, weak) in sealed {
            sealed.retire();
            assert!(weak.upgrade().is_none());
        }
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.retirements, 8);
    }

    #[test]
    fn closed_or_terminal_domains_consume_inputs_without_registration_leaks() {
        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain, fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        fragment_owner.close();
        let (proof, _report, weak) = structural_proof();
        assert_eq!(
            fragment_domain.begin_local(proof, manifest).unwrap_err(),
            FragmentBuildRejection::DomainClosed
        );
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
        drop(manifest_owner);

        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        drop(runtime_owner);
        let (proof, _report, weak) = structural_proof();
        assert_eq!(
            fragment_domain.begin_local(proof, manifest).unwrap_err(),
            FragmentBuildRejection::VmTerminal
        );
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn cross_vm_transfer_consumes_and_retires_unique_authority() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (sealed, weak) = sealed(&fragment_domain);
        let foreign_publication_domain = TestPublicationDomain::new(VmIdentityDomain::new());
        let foreign_target = foreign_publication_domain.target();
        assert_eq!(
            sealed.into_transit(foreign_target.claim()).unwrap_err(),
            UniqueFragmentTransferRejection::DestinationVmMismatch
        );
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.transfer_vm_rejections, 1);
        assert_eq!(snapshot.transfers, 0);
        assert_eq!(snapshot.retirements, 1);
        assert_eq!(snapshot.live_registrations, 0);
        assert!(weak.upgrade().is_none());
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn terminal_vm_consumes_unique_share_without_publishing_shared_authority() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (sealed, weak) = sealed(&fragment_domain);
        drop(runtime_owner);

        assert_eq!(
            sealed.into_shared().unwrap_err(),
            FragmentShareRejection::VmTerminal
        );
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.shares, 0);
        assert_eq!(snapshot.share_vm_terminal_rejections, 1);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.retirements, 1);
        assert!(weak.upgrade().is_none());
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn vm_terminalization_rejects_seal_transfer_and_admission_publication() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, _report, weak) = structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let building = fragment_domain.begin_local(proof, manifest).unwrap();
        drop(runtime_owner);
        assert_eq!(
            fragment_domain.empty_local_manifest().unwrap_err(),
            FragmentBuildRejection::VmTerminal
        );
        assert_eq!(
            building.seal().unwrap_err(),
            FragmentBuildRejection::VmTerminal
        );
        assert!(weak.upgrade().is_none());
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.builds, 1);
        assert_eq!(snapshot.seals, 0);
        assert_eq!(snapshot.seal_vm_terminal_rejections, 1);
        assert_eq!(snapshot.retirements, 1);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);

        let vm = VmIdentityDomain::new();
        let mut publication_domain = TestPublicationDomain::new(vm.clone());
        let (_manifest_owner, _, _fragment_owner, fragment_domain) = protocol(vm.clone());
        let (sealed, weak) = sealed(&fragment_domain);
        let target = publication_domain.target();
        publication_domain.terminalize_vm_identity();
        assert_eq!(
            sealed.into_transit(target.claim()).unwrap_err(),
            UniqueFragmentTransferRejection::DestinationVmTerminal
        );
        assert!(weak.upgrade().is_none());
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.transfer_vm_terminal_rejections, 1);
        assert_eq!(snapshot.retirements, 1);

        let vm = VmIdentityDomain::new();
        let mut publication_domain = TestPublicationDomain::new(vm.clone());
        let (_manifest_owner, _, _fragment_owner, fragment_domain) = protocol(vm.clone());
        let target = publication_domain.target();
        let (in_transit, ticket, destination, weak) = transit(&fragment_domain, &target);
        publication_domain.terminalize_vm_identity();
        assert_eq!(
            in_transit.admit(ticket, destination).unwrap_err(),
            UniqueFragmentAdmissionRejection::DestinationVmTerminal
        );
        assert!(weak.upgrade().is_none());
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.destination_vm_terminal_rejections, 1);
        assert_eq!(snapshot.retirements, 1);
    }

    #[test]
    fn ordinary_drop_retires_each_unique_state_without_duplicate_cleanup() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let publication_domain = TestPublicationDomain::new(vm);
        let target = publication_domain.target();

        let (proof, _report, building_probe) = structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let building = fragment_domain.begin_local(proof, manifest).unwrap();
        drop(building);
        assert!(building_probe.upgrade().is_none());

        let (sealed, sealed_probe) = sealed(&fragment_domain);
        drop(sealed);
        assert!(sealed_probe.upgrade().is_none());

        let (in_transit, _, _, transit_probe) = transit(&fragment_domain, &target);
        drop(in_transit);
        assert!(transit_probe.upgrade().is_none());

        let (in_transit, ticket, destination, candidate_probe) = transit(&fragment_domain, &target);
        let candidate = in_transit.admit(ticket, destination).unwrap();
        drop(candidate);
        assert!(candidate_probe.upgrade().is_none());

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.builds, 4);
        assert_eq!(snapshot.retirements, 4);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_backing_requested_bytes, 0);
        assert_eq!(snapshot.live_backing_requested_allocations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 4);
    }

    #[test]
    fn admission_rejects_vm_generation_epoch_and_manifest_mismatch() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let publication_domain = TestPublicationDomain::new(vm.clone());
        let target = publication_domain.target();
        let alternate_target = publication_domain.target();

        let (in_transit, ticket, _destination, weak) = transit(&fragment_domain, &target);
        let foreign_publication_domain = TestPublicationDomain::new(VmIdentityDomain::new());
        let foreign_target = foreign_publication_domain.target();
        assert_eq!(
            in_transit
                .admit(ticket, foreign_target.claim())
                .unwrap_err(),
            UniqueFragmentAdmissionRejection::DestinationVmMismatch
        );
        assert!(weak.upgrade().is_none());

        let (in_transit, mut ticket, destination, weak) = transit(&fragment_domain, &target);
        ticket.source_vm = VmIdentityDomain::new();
        assert_eq!(
            in_transit.admit(ticket, destination).unwrap_err(),
            UniqueFragmentAdmissionRejection::SourceVmMismatch
        );
        assert!(weak.upgrade().is_none());

        let (in_transit, mut ticket, destination, weak) = transit(&fragment_domain, &target);
        ticket.destination = alternate_target.claim();
        assert_eq!(
            in_transit.admit(ticket, destination).unwrap_err(),
            UniqueFragmentAdmissionRejection::TransferDestinationMismatch
        );
        assert!(weak.upgrade().is_none());

        let (in_transit, ticket, _destination, weak) = transit(&fragment_domain, &target);
        assert_eq!(
            in_transit
                .admit(ticket, alternate_target.claim())
                .unwrap_err(),
            UniqueFragmentAdmissionRejection::DestinationGenerationMismatch
        );
        assert!(weak.upgrade().is_none());

        let mut epoch_target = publication_domain.target();
        let (in_transit, ticket, _destination, weak) = transit(&fragment_domain, &epoch_target);
        epoch_target.advance_scope_epoch(&publication_domain);
        assert_eq!(
            in_transit.admit(ticket, epoch_target.claim()).unwrap_err(),
            UniqueFragmentAdmissionRejection::DestinationEpochMismatch
        );
        assert!(weak.upgrade().is_none());

        let (in_transit, mut ticket, destination, weak) = transit(&fragment_domain, &target);
        ticket.identity.fragment_generation = FragmentOwnerGeneration(nonzero(u64::MAX));
        assert_eq!(
            in_transit.admit(ticket, destination).unwrap_err(),
            UniqueFragmentAdmissionRejection::FragmentGenerationMismatch
        );
        assert!(weak.upgrade().is_none());

        let other_manifest = fragment_domain.empty_local_manifest().unwrap();
        let other_manifest_generation = other_manifest.generation();
        other_manifest.retire();
        let (in_transit, mut ticket, destination, weak) = transit(&fragment_domain, &target);
        ticket.identity.manifest_generation = other_manifest_generation;
        assert_eq!(
            in_transit.admit(ticket, destination).unwrap_err(),
            UniqueFragmentAdmissionRejection::ManifestGenerationMismatch
        );
        assert!(weak.upgrade().is_none());

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.admission_attempts, 7);
        assert_eq!(snapshot.admitted_candidates, 0);
        assert_eq!(snapshot.source_vm_rejections, 1);
        assert_eq!(snapshot.transfer_destination_rejections, 1);
        assert_eq!(snapshot.destination_vm_rejections, 1);
        assert_eq!(snapshot.destination_generation_rejections, 1);
        assert_eq!(snapshot.destination_epoch_rejections, 1);
        assert_eq!(snapshot.fragment_generation_rejections, 1);
        assert_eq!(snapshot.manifest_generation_rejections, 1);
        assert_eq!(snapshot.retirements, 7);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_backing_requested_bytes, 0);
        assert_eq!(snapshot.live_backing_requested_allocations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 8);
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        #[test]
        fn shared_root_clone_and_drop_order_has_one_final_terminal(
            operations in proptest::collection::vec(any::<u8>(), 0..48),
        ) {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
                protocol(vm);
            let (proof, _report, weak) = multi_root_structural_proof();
            let manifest = fragment_domain.empty_local_manifest().unwrap();
            let shared = fragment_domain
                .begin_local(proof, manifest)
                .unwrap()
                .seal()
                .unwrap()
                .into_shared()
                .unwrap();
            let roots = shared.publish_roots().unwrap();
            let mut capabilities = roots.into_roots();
            for root in &capabilities {
                prop_assert!(root.resolve().is_ok());
            }
            drop(shared);

            for operation in operations {
                if capabilities.is_empty() {
                    prop_assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
                    prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
                    continue;
                }
                let index = usize::from(operation) % capabilities.len();
                if operation & 1 == 0 {
                    capabilities.push(capabilities[index].clone());
                } else {
                    drop(capabilities.swap_remove(index));
                }
                let snapshot = fragment_domain.lifecycle_snapshot();
                if capabilities.is_empty() {
                    prop_assert_eq!(snapshot.live_registrations, 0);
                    prop_assert_eq!(snapshot.retirements, 1);
                    prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
                    prop_assert!(weak.upgrade().is_none());
                } else {
                    prop_assert_eq!(snapshot.live_registrations, 1);
                    prop_assert_eq!(snapshot.retirements, 0);
                    prop_assert_eq!(manifest_domain.conservation().retired_manifests, 0);
                    prop_assert!(weak.upgrade().is_some());
                }
            }

            capabilities.clear();
            let snapshot = fragment_domain.lifecycle_snapshot();
            prop_assert_eq!(snapshot.live_registrations, 0);
            prop_assert_eq!(snapshot.retirements, 1);
            prop_assert_eq!(manifest_domain.conservation().retired_manifests, 1);
            prop_assert!(weak.upgrade().is_none());
        }
    }
}
