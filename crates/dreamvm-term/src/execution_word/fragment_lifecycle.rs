//! Local immutable `fragment-v1` ownership joined to the structural proof.
//!
//! This packet admits tuple, cons, flat-map and topology-neutral raw-HAMT pair
//! maps, dormant Fun, numeric, VM-local and manifest-joined ordinary External
//! identity, NativeRecord, Binary/BitBinary, Resource, and MagicRef scanners.
//! Flat maps preserve checked alternating physical fields without asserting
//! semantic order. Binary, Resource, MagicRef, and ordinary External identity
//! loci bind bijectively to private frozen-owner manifest entries; every other
//! admitted family keeps the manifest empty. Unique ownership can enter the
//! private B5 heap-copy precursor or irreversibly become immutable shared
//! ownership. A shared root capability always carries the exact shared owner
//! and its opaque [`RootId`].
//!
//! There is exactly one transfer path. The private B5 heap-copy transfer
//! consumes unique backing into a destination-bound transit which retires on
//! rejection, cancellation, receiver loss, or unwind. It uses no attachment,
//! compact-coordinate, publication-guard, or witness authority. Shared owners
//! cannot transfer at all. Slice 5c may open an attachment path later, but no
//! attachment machinery exists for it today.

#[cfg(test)]
mod test_support;
#[cfg(test)]
use test_support::{
    CONTAINED_BINARY_OWNER_DROP_FAULT, ContainedOwnerPanicPayload,
    EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT, EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT,
    FRAGMENT_HEAP_COPY_ADMISSION_PANIC, FRAGMENT_HEAP_COPY_RETIRE_PANIC,
    FRAGMENT_HEAP_COPY_TRANSFER_PANIC, FragmentBinarySourceFailure, FragmentBinarySourceGroup,
    FragmentBinarySourceRejection, FragmentExternalIdentitySourceFailure,
    FragmentExternalIdentitySourceGroup, FragmentExternalIdentitySourceRejection,
    FragmentHeapCopyLifecycleSnapshot, FragmentMagicSourceFailure, FragmentMagicSourceGroup,
    FragmentManifestAcquireRejection, FragmentManifestBuilder, FragmentResourceSourceFailure,
    FragmentResourceSourceGroup, FragmentResourceSourceRejection, MAGIC_OWNER_BOX_CAPACITY_FAULT,
    MAGIC_OWNER_BOX_RESERVE_FAULT, MANIFEST_JOIN_STORAGE_FAULT, OWNED_TERM_COHORT_STORAGE_FAULT,
    RESOURCE_OWNER_BOX_CAPACITY_FAULT, RESOURCE_OWNER_BOX_RESERVE_FAULT,
    arm_contained_binary_owner_drop_fault, arm_external_identity_owner_box_capacity_fault,
    arm_external_identity_owner_box_reserve_fault, arm_magic_owner_box_capacity_fault,
    arm_magic_owner_box_reserve_fault, arm_manifest_join_storage_fault,
    arm_owned_term_cohort_storage_fault, arm_post_join_lifecycle_fault,
    arm_resource_owner_box_capacity_fault, arm_resource_owner_box_reserve_fault,
    inject_post_join_lifecycle_fault, record_heap_copy_admission_rejection,
    record_heap_copy_clock_rejection,
};
#[cfg(test)]
pub(in crate::execution_word) use test_support::{
    FragmentMagicSourceRejection, arm_fragment_heap_copy_admission_panic_for_test,
    arm_fragment_heap_copy_rejection_panic_for_test, arm_fragment_heap_copy_retire_panic_for_test,
    arm_fragment_heap_copy_transfer_panic_for_test,
};

use super::structural_fragment::FragmentBox;
use core::marker::PhantomData;
use dreamvm_alloc::capture_allocator;
#[cfg(any(test, feature = "test-observability"))]
use std::cell::Cell;
#[cfg(test)]
std::thread_local! {
    static OWNED_ROOT_PREPARATION_ALLOCATION_FAULT: Cell<bool> = const { Cell::new(false) };
    static OWNED_ROOT_PREPARATION_TERMINALIZE_AFTER_RESERVE:
        std::cell::RefCell<Option<crate::VmIdentityRuntimeOwner>> = const { std::cell::RefCell::new(None) };
}

#[cfg(any(test, feature = "test-observability"))]
std::thread_local! {
    static SHARED_ROOT_PUBLICATION_FAULT_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
}

#[cfg(any(test, feature = "test-observability"))]
/// Arm the existing per-thread root-publication refusal after this many roots.
/// This hidden seam exercises the actual consuming Fragment publication path.
#[doc(hidden)]
pub fn arm_shared_root_publication_fault_after(published: usize) {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| {
        assert!(
            armed.replace(Some(published)).is_none(),
            "shared-root publication fault already armed"
        );
    });
}

#[cfg(any(test, feature = "test-observability"))]
/// Whether this test thread has not yet reached its armed publication refusal.
#[doc(hidden)]
pub fn shared_root_publication_fault_is_armed() -> bool {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| armed.get().is_some())
}

#[cfg(any(test, feature = "test-observability"))]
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

use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use erly_symbols::Atom;

use crate::binary_storage::{
    BinaryOwnerLease, BinaryOwnerLeaseRejection, BinaryRefcInfo, BinaryStorage,
};
#[cfg(test)]
use crate::external_manifest::ManifestBuilder;
use crate::external_manifest::{
    ExternalLeaseKind, ExternalManifest, ExternalManifestDomain, ExternalManifestVmOwner,
    ExternalOwnerGeneration, ManifestAcquireFailure, ManifestDomainError, ManifestGeneration,
    ManifestLeaseId, ManifestLeaseMetadata, ManifestSegment,
};
use crate::vm_identity::{
    FragmentGenerationMintError, LocalIdentityMaterialization, LocalReferenceProjectionRejection,
    ValidatedLocalIdentityPayload,
};
use crate::{AtomIndex, MagicPayload, Pid, Port, Ref, ResourceRef, VmIdentityDomain};

use super::AtomResolver;
use super::MAX_EXECUTION_EXTERNAL_OWNER_SLOT;
#[cfg(test)]
use super::StructuralFragmentSealReport;
use super::persistent_map::{
    PersistentRoot, PersistentTermValuePublication, PersistentTermValueSource,
};
use super::persistent_map_store::{
    ModuleLiteralMapLineage, ModuleLiteralMapLineageOwner, ModuleLiteralMapRepresentation,
    PersistentMapStore, PersistentNestedStoreEdge, PersistentNestedStoreIdentity,
};
use super::structural_fragment::{
    FragmentBinaryProjection, FragmentManifestProjection, FragmentObjectShape,
    FragmentRootLocation, FragmentRootShape, ResolvedFragmentRoot, ValidatedFragmentRootTable,
};
use super::term_domain::{
    ActivatedModuleLiteralHamtCohort, FragmentHeapCopyBinding, FragmentHeapCopyBindingRejection,
    FragmentHeapCopyDestination, TermDomainClockRejection,
};
use super::{
    ExecutionWord, ExecutionWordError, ExternalKind, FragmentBackingRejection, FragmentBackingV1,
    PortableImmediate, PortableImmediateRejection, ValidatedFragmentStorageProof,
};
use super::{ObjectKind, SegmentId, WordOffset};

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnedTermCohortStorageFault {
    Retained,
    PreparedRoles,
    PreparedRoots,
}

fn take_owned_term_cohort_storage_fault(point: OwnedTermCohortStorageFault) -> bool {
    #[cfg(test)]
    {
        OWNED_TERM_COHORT_STORAGE_FAULT.with(|armed| {
            (armed.get() == Some(point))
                .then(|| armed.set(None))
                .is_some()
        })
    }
    #[cfg(not(test))]
    {
        let _ = point;
        false
    }
}

enum FragmentLeaseOwner {
    Binary(BinaryOwnerLease),
    Resource(FragmentBox<ResourceRef>),
    Magic(FragmentBox<FragmentMagicOwner>),
    ExternalIdentity(FragmentBox<FragmentExternalIdentityOwner>),
    PersistentMap(Arc<PersistentMapStore>),
}

#[derive(Debug)]
enum FragmentExternalIdentityOwner {
    Ref(Ref),
    Port(Port),
    Pid(Pid),
}

impl FragmentExternalIdentityOwner {
    fn kind(&self) -> ObjectKind {
        match self {
            Self::Ref(_) => ObjectKind::Ref,
            Self::Port(_) => ObjectKind::Port,
            Self::Pid(_) => ObjectKind::Pid,
        }
    }

    fn retained_in(self, vm: &VmIdentityDomain) -> Result<Self, FragmentBuildRejection> {
        let admission = |_| FragmentBuildRejection::ManifestStorage;
        Ok(match self {
            Self::Ref(identity) => Self::Ref(identity.retained_in(vm).map_err(admission)?),
            Self::Port(identity) => Self::Port(identity.retained_in(vm).map_err(admission)?),
            Self::Pid(identity) => Self::Pid(identity.retained_in(vm).map_err(admission)?),
        })
    }

    fn clone_exact(&self) -> Self {
        match self {
            Self::Ref(identity) => Self::Ref(identity.clone()),
            Self::Port(identity) => Self::Port(identity.clone()),
            Self::Pid(identity) => Self::Pid(identity.clone()),
        }
    }
}

struct FragmentMagicOwner {
    identity: Ref,
    payload: MagicPayload,
}

struct ContainedFragmentLeaseOwner(Option<FragmentLeaseOwner>);

impl ContainedFragmentLeaseOwner {
    fn binary(owner: BinaryOwnerLease) -> Self {
        Self(Some(FragmentLeaseOwner::Binary(owner)))
    }

    #[cfg(test)]
    fn resource(owner: impl Into<FragmentBox<ResourceRef>>) -> Self {
        let owner = owner.into();
        assert_eq!(owner.len(), 1, "one Resource locus owns one manifest entry");
        Self(Some(FragmentLeaseOwner::Resource(owner)))
    }

    #[cfg(test)]
    fn magic(owner: impl Into<FragmentBox<FragmentMagicOwner>>) -> Self {
        let owner = owner.into();
        assert_eq!(owner.len(), 1, "one MagicRef locus owns one manifest entry");
        Self(Some(FragmentLeaseOwner::Magic(owner)))
    }

    fn external_identity(owner: impl Into<FragmentBox<FragmentExternalIdentityOwner>>) -> Self {
        let owner = owner.into();
        assert_eq!(
            owner.len(),
            1,
            "one external identity locus owns one manifest entry"
        );
        Self(Some(FragmentLeaseOwner::ExternalIdentity(owner)))
    }

    fn binary_owner(&self) -> Option<&BinaryOwnerLease> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::Binary(owner) => Some(owner),
            FragmentLeaseOwner::Resource(_) => None,
            FragmentLeaseOwner::Magic(_) | FragmentLeaseOwner::ExternalIdentity(_) => None,
            FragmentLeaseOwner::PersistentMap(_) => None,
        }
    }

    fn resource_owner(&self) -> Option<&ResourceRef> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::Binary(_) => None,
            FragmentLeaseOwner::Resource(owners) => {
                let [owner] = owners.as_ref() else {
                    panic!("one Resource locus owns one manifest entry");
                };
                Some(owner)
            }
            FragmentLeaseOwner::Magic(_) | FragmentLeaseOwner::ExternalIdentity(_) => None,
            FragmentLeaseOwner::PersistentMap(_) => None,
        }
    }

    fn magic_owner(&self) -> Option<&FragmentMagicOwner> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::Binary(_)
            | FragmentLeaseOwner::Resource(_)
            | FragmentLeaseOwner::ExternalIdentity(_)
            | FragmentLeaseOwner::PersistentMap(_) => None,
            FragmentLeaseOwner::Magic(owners) => {
                let [owner] = owners.as_ref() else {
                    panic!("one MagicRef locus owns one manifest entry");
                };
                Some(owner)
            }
        }
    }

    fn external_identity_owner(&self) -> Option<&FragmentExternalIdentityOwner> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::ExternalIdentity(owners) => {
                let [owner] = owners.as_ref() else {
                    panic!("one external identity locus owns one manifest entry");
                };
                Some(owner)
            }
            FragmentLeaseOwner::Binary(_)
            | FragmentLeaseOwner::Resource(_)
            | FragmentLeaseOwner::Magic(_)
            | FragmentLeaseOwner::PersistentMap(_) => None,
        }
    }

    fn persistent_map_owner(&self) -> Option<&Arc<PersistentMapStore>> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::PersistentMap(owner) => Some(owner),
            FragmentLeaseOwner::Binary(_)
            | FragmentLeaseOwner::Resource(_)
            | FragmentLeaseOwner::Magic(_)
            | FragmentLeaseOwner::ExternalIdentity(_) => None,
        }
    }

    fn retained_nested_storage_report(&self) -> Option<(u64, u64)> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::Binary(_) => Some((0, 0)),
            FragmentLeaseOwner::Resource(owners) => {
                let [_] = owners.as_ref() else {
                    return None;
                };
                Some((u64::try_from(core::mem::size_of::<ResourceRef>()).ok()?, 1))
            }
            FragmentLeaseOwner::Magic(owners) => {
                let [_] = owners.as_ref() else {
                    return None;
                };
                Some((
                    u64::try_from(core::mem::size_of::<FragmentMagicOwner>()).ok()?,
                    1,
                ))
            }
            FragmentLeaseOwner::ExternalIdentity(owners) => {
                let [_] = owners.as_ref() else {
                    return None;
                };
                Some((
                    u64::try_from(core::mem::size_of::<FragmentExternalIdentityOwner>()).ok()?,
                    1,
                ))
            }
            FragmentLeaseOwner::PersistentMap(_) => Some((0, 0)),
        }
    }

    #[cfg(test)]
    fn clone_binary_exact(&self) -> Option<Self> {
        Some(Self::binary(self.binary_owner()?.clone_exact()))
    }
}

/// Move-only owner plan for one manifest carrier emitted by the RegionSet
/// detach transaction.
pub(super) struct RegionSetDetachBinaryManifestEntry {
    owner: ContainedFragmentLeaseOwner,
    segment: SegmentId,
    lease_word_offset: WordOffset,
}

/// Move-only owner plan for one portable module-literal manifest locus.
enum ModuleLiteralManifestOwner {
    Binary(BinaryOwnerLease),
    ExternalIdentity(FragmentExternalIdentityOwner),
}

/// One exact Binary or external-identity locus prepared by module activation.
pub(super) struct ModuleLiteralManifestEntry {
    owner: ModuleLiteralManifestOwner,
    segment: SegmentId,
    lease_word_offset: WordOffset,
}

impl ModuleLiteralManifestEntry {
    pub(super) fn binary(
        storage: BinaryStorage,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, (BinaryStorage, BinaryOwnerLeaseRejection)> {
        let owner = BinaryOwnerLease::try_from_storage(storage)
            .map_err(|failure| (failure.storage, failure.rejection))?;
        Ok(Self {
            owner: ModuleLiteralManifestOwner::Binary(owner),
            segment,
            lease_word_offset,
        })
    }

    pub(super) const fn external_ref(
        identity: Ref,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Self {
        Self {
            owner: ModuleLiteralManifestOwner::ExternalIdentity(
                FragmentExternalIdentityOwner::Ref(identity),
            ),
            segment,
            lease_word_offset,
        }
    }

    pub(super) const fn external_port(
        identity: Port,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Self {
        Self {
            owner: ModuleLiteralManifestOwner::ExternalIdentity(
                FragmentExternalIdentityOwner::Port(identity),
            ),
            segment,
            lease_word_offset,
        }
    }

    pub(super) const fn external_pid(
        identity: Pid,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Self {
        Self {
            owner: ModuleLiteralManifestOwner::ExternalIdentity(
                FragmentExternalIdentityOwner::Pid(identity),
            ),
            segment,
            lease_word_offset,
        }
    }
}

impl RegionSetDetachBinaryManifestEntry {
    pub(super) fn try_from_prepared_bytes(
        bytes: Vec<u8>,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, triomphe::AllocError> {
        BinaryOwnerLease::try_from_prepared_bytes(bytes)
            .map(|owner| Self::new(owner, segment, lease_word_offset))
    }

    pub(super) const fn new(
        owner: BinaryOwnerLease,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Self {
        Self {
            owner: ContainedFragmentLeaseOwner(Some(FragmentLeaseOwner::Binary(owner))),
            segment,
            lease_word_offset,
        }
    }

    pub(super) fn resource(
        owner: ResourceRef,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, ResourceRef> {
        exact_resource_owner_box(ContainedResourceRef::new(owner))
            .map(|owner| Self {
                owner: ContainedFragmentLeaseOwner(Some(FragmentLeaseOwner::Resource(owner))),
                segment,
                lease_word_offset,
            })
            .map_err(ContainedResourceRef::into_resource)
    }

    pub(super) fn magic(
        identity: Ref,
        payload: MagicPayload,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, (Ref, MagicPayload)> {
        exact_magic_owner_box(ContainedFragmentMagicOwner::new(identity, payload))
            .map(|owner| Self {
                owner: ContainedFragmentLeaseOwner(Some(FragmentLeaseOwner::Magic(owner))),
                segment,
                lease_word_offset,
            })
            .map_err(ContainedFragmentMagicOwner::into_parts)
    }

    pub(super) fn external_ref(
        identity: Ref,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, Ref> {
        Self::external_identity(
            FragmentExternalIdentityOwner::Ref(identity),
            segment,
            lease_word_offset,
        )
        .map_err(|owner| match owner {
            FragmentExternalIdentityOwner::Ref(identity) => identity,
            _ => unreachable!("the exact constructor preserves identity kind"),
        })
    }

    pub(super) fn external_port(
        identity: Port,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, Port> {
        Self::external_identity(
            FragmentExternalIdentityOwner::Port(identity),
            segment,
            lease_word_offset,
        )
        .map_err(|owner| match owner {
            FragmentExternalIdentityOwner::Port(identity) => identity,
            _ => unreachable!("the exact constructor preserves identity kind"),
        })
    }

    pub(super) fn external_pid(
        identity: Pid,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, Pid> {
        Self::external_identity(
            FragmentExternalIdentityOwner::Pid(identity),
            segment,
            lease_word_offset,
        )
        .map_err(|owner| match owner {
            FragmentExternalIdentityOwner::Pid(identity) => identity,
            _ => unreachable!("the exact constructor preserves identity kind"),
        })
    }

    fn external_identity(
        owner: FragmentExternalIdentityOwner,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<Self, FragmentExternalIdentityOwner> {
        exact_external_identity_owner_box(owner).map(|owner| Self {
            owner: ContainedFragmentLeaseOwner(Some(FragmentLeaseOwner::ExternalIdentity(owner))),
            segment,
            lease_word_offset,
        })
    }

    pub(super) const fn persistent_map(
        owner: Arc<PersistentMapStore>,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Self {
        Self {
            owner: ContainedFragmentLeaseOwner(Some(FragmentLeaseOwner::PersistentMap(owner))),
            segment,
            lease_word_offset,
        }
    }
}

impl Drop for ContainedFragmentLeaseOwner {
    fn drop(&mut self) {
        let Some(owner) = self.0.take() else {
            return;
        };
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(owner);
            #[cfg(test)]
            CONTAINED_BINARY_OWNER_DROP_FAULT.with(|armed| {
                if let Some(payload_drops) = armed.borrow_mut().take() {
                    std::panic::panic_any(ContainedOwnerPanicPayload(payload_drops));
                }
            });
        })) {
            core::mem::forget(payload);
        }
    }
}

struct ContainedResourceRef(Option<ResourceRef>);

impl ContainedResourceRef {
    fn new(resource: ResourceRef) -> Self {
        Self(Some(resource))
    }

    #[cfg(test)]
    fn get(&self) -> &ResourceRef {
        self.0.as_ref().expect("live contained ResourceRef")
    }

    fn take(&mut self) -> ResourceRef {
        self.0.take().expect("live contained ResourceRef")
    }

    fn into_resource(mut self) -> ResourceRef {
        self.take()
    }
}

impl Drop for ContainedResourceRef {
    fn drop(&mut self) {
        let Some(resource) = self.0.take() else {
            return;
        };
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            drop(resource);
        })) {
            core::mem::forget(payload);
        }
    }
}

struct ContainedFragmentMagicOwner(Option<FragmentMagicOwner>);

impl ContainedFragmentMagicOwner {
    fn new(identity: Ref, payload: MagicPayload) -> Self {
        Self(Some(FragmentMagicOwner { identity, payload }))
    }

    #[cfg(test)]
    fn get(&self) -> &FragmentMagicOwner {
        self.0.as_ref().expect("live contained MagicRef owner")
    }

    fn take(&mut self) -> FragmentMagicOwner {
        self.0.take().expect("live contained MagicRef owner")
    }

    fn into_parts(mut self) -> (Ref, MagicPayload) {
        let owner = self.take();
        (owner.identity, owner.payload)
    }
}

struct FragmentLeaseCarrier {
    owner: ContainedFragmentLeaseOwner,
    owner_generation: ExternalOwnerGeneration,
    segment: SegmentId,
    lease_word_offset: WordOffset,
}

/// Opaque local manifest for one structural Fragment proof.
#[doc(hidden)]
#[must_use = "a local Fragment manifest must join or retire"]
pub struct LocalFragmentManifest {
    inner: ExternalManifest<FragmentLeaseCarrier>,
}

impl LocalFragmentManifest {
    /// Exact manifest generation bound by the Fragment lifecycle join.
    #[must_use]
    pub const fn generation(&self) -> ManifestGeneration {
        self.inner.generation()
    }

    /// Whether this manifest retains no external owner capabilities.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.inner.is_empty()
    }

    fn domain(&self) -> &ExternalManifestDomain {
        self.inner.domain()
    }

    #[cfg(test)]
    fn retained_storage_report(&self) -> Option<(u64, u64)> {
        let report = self.inner.retained_storage_report()?;
        self.inner.leases().try_fold(
            (report.requested_bytes, report.requested_allocations),
            |(bytes, allocations), lease| {
                let (nested_bytes, nested_allocations) =
                    lease.carrier().owner.retained_nested_storage_report()?;
                Some((
                    bytes.checked_add(nested_bytes)?,
                    allocations.checked_add(nested_allocations)?,
                ))
            },
        )
    }

    #[cfg(test)]
    fn retained_binary_charge(&self) -> Option<u64> {
        self.inner.leases().try_fold(0_u64, |total, lease| {
            let Some(owner) = lease.carrier().owner.binary_owner() else {
                return Some(total);
            };
            let charge = u64::try_from(owner.retained_byte_charge()).ok()?;
            total.checked_add(charge)
        })
    }

    fn retire(self) {
        self.inner.retire();
    }
}

impl fmt::Debug for LocalFragmentManifest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LocalFragmentManifest")
            .field("generation", &self.generation())
            .field("entries", &self.inner.len())
            .finish_non_exhaustive()
    }
}

type OwnerVec<T> = allocator_api2::vec::Vec<T, dreamvm_alloc::OriginAllocator>;

/// Reserve the one exact-capacity slot of a single-entry owner box.
///
/// `injected` is the test fault seam; production passes `false`.
fn reserve_single_owner<T>(injected: bool) -> Option<OwnerVec<T>> {
    let mut owners = allocator_api2::vec::Vec::new_in(capture_allocator());
    if injected || owners.try_reserve_exact(1).is_err() || owners.capacity() != 1 {
        return None;
    }
    Some(owners)
}

/// Fill the reserved slot and freeze the box at exactly one entry.
fn finish_single_owner<T>(mut owners: OwnerVec<T>, owner: T, locus: &str) -> FragmentBox<T> {
    owners.push(owner);
    assert_eq!(owners.len(), 1, "one {locus} locus owns one manifest entry");
    assert_eq!(owners.capacity(), 1, "exact {locus} owner box stays exact");
    owners.into_boxed_slice().into()
}

fn exact_resource_owner_box(
    mut owner: ContainedResourceRef,
) -> Result<FragmentBox<ResourceRef>, ContainedResourceRef> {
    #[cfg(test)]
    let injected = RESOURCE_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || RESOURCE_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    let Some(owners) = reserve_single_owner(injected) else {
        return Err(owner);
    };
    Ok(finish_single_owner(owners, owner.take(), "Resource"))
}

fn exact_magic_owner_box(
    mut owner: ContainedFragmentMagicOwner,
) -> Result<FragmentBox<FragmentMagicOwner>, ContainedFragmentMagicOwner> {
    #[cfg(test)]
    let injected = MAGIC_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || MAGIC_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    let Some(owners) = reserve_single_owner(injected) else {
        return Err(owner);
    };
    Ok(finish_single_owner(owners, owner.take(), "MagicRef"))
}

fn exact_external_identity_owner_box(
    owner: FragmentExternalIdentityOwner,
) -> Result<FragmentBox<FragmentExternalIdentityOwner>, FragmentExternalIdentityOwner> {
    #[cfg(test)]
    let injected = EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    let Some(owners) = reserve_single_owner(injected) else {
        return Err(owner);
    };
    Ok(finish_single_owner(owners, owner, "external identity"))
}

pub(super) enum JoinedFragmentBinaryProjection<'backing> {
    Inline {
        kind: ObjectKind,
        bit_len: u64,
        data: &'backing [super::FragmentStorageWord],
    },
    Leased {
        kind: ObjectKind,
        bit_len: u64,
        bit_start: u64,
        carrier: ResolvedFragmentRoot,
        owner: &'backing BinaryOwnerLease,
    },
}

#[derive(Clone, Copy)]
enum JoinedFragmentBinarySemanticStorage<'backing> {
    Inline(&'backing [super::FragmentStorageWord]),
    Leased {
        bit_start: u64,
        owner: &'backing BinaryOwnerLease,
    },
}

/// Manifest-joined bit-only view for the private persistent semantic kernel.
///
/// This view exposes no owner, storage, lease identity, clone, recovery, or
/// materialization capability. Bits are indexed MSB-first in BEAM order.
#[derive(Clone, Copy)]
pub(super) struct JoinedFragmentBinarySemanticView<'backing> {
    kind: ObjectKind,
    bit_len: u64,
    storage: JoinedFragmentBinarySemanticStorage<'backing>,
}

impl JoinedFragmentBinarySemanticView<'_> {
    pub(super) fn flat_copy_words(self) -> u64 {
        match self.storage {
            JoinedFragmentBinarySemanticStorage::Inline(_) => 2 + self.bit_len.div_ceil(64),
            JoinedFragmentBinarySemanticStorage::Leased { .. } => 8,
        }
    }

    pub(super) const fn kind(self) -> ObjectKind {
        self.kind
    }

    pub(super) const fn bit_len(self) -> u64 {
        self.bit_len
    }

    pub(super) fn chunk_bits(self, start: u64) -> Option<(u64, u8)> {
        if start >= self.bit_len {
            return None;
        }
        let width = u8::try_from((self.bit_len - start).min(64)).ok()?;
        if width == 64 {
            match self.storage {
                JoinedFragmentBinarySemanticStorage::Inline(words) if start.is_multiple_of(64) => {
                    let word = words.get(usize::try_from(start / 64).ok()?)?;
                    return Some((word.scalar_payload_bits(), width));
                }
                JoinedFragmentBinarySemanticStorage::Leased { bit_start, owner } => {
                    let absolute = bit_start.checked_add(start)?;
                    if absolute.is_multiple_of(8) {
                        let first = usize::try_from(absolute / 8).ok()?;
                        let bytes: [u8; 8] = owner
                            .accessible_bytes()
                            .get(first..first.checked_add(8)?)?
                            .try_into()
                            .ok()?;
                        return Some((u64::from_be_bytes(bytes), width));
                    }
                }
                _ => {}
            }
        }
        let mut chunk = 0_u64;
        for offset in 0..u64::from(width) {
            let index = start.checked_add(offset)?;
            let bit = match self.storage {
                JoinedFragmentBinarySemanticStorage::Inline(words) => {
                    let word = words.get(usize::try_from(index / 64).ok()?)?;
                    (word.scalar_payload_bits() >> (63 - (index % 64))) & 1
                }
                JoinedFragmentBinarySemanticStorage::Leased { bit_start, owner } => {
                    let absolute = bit_start.checked_add(index)?;
                    let byte = *owner
                        .accessible_bytes()
                        .get(usize::try_from(absolute / 8).ok()?)?;
                    u64::from((byte >> (7 - (absolute % 8))) & 1)
                }
            };
            chunk |= bit << (63 - offset);
        }
        Some((chunk, width))
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct FragmentBinaryLeaseObservation {
    pub(super) retained_words: usize,
    pub(super) lease_count: usize,
}

pub(super) struct JoinedFragmentResourceProjection<'backing> {
    pub(super) owner: &'backing ResourceRef,
}

/// Borrowed identity-only view of one manifest-joined legacy resource.
///
/// This view cannot clone, close, downcast, or otherwise operate on the
/// resource. It exposes only the pointer-identity operations needed by the
/// private persistent semantic kernel.
#[derive(Clone, Copy)]
pub(super) struct JoinedFragmentResourceIdentity<'backing> {
    owner: &'backing ResourceRef,
}

impl JoinedFragmentResourceIdentity<'_> {
    pub(super) fn clone_resource(self) -> ResourceRef {
        self.owner.clone()
    }

    pub(super) fn ptr_eq(self, other: Self) -> bool {
        self.owner.ptr_eq(other.owner)
    }

    pub(super) fn ptr_eq_resource(self, other: &ResourceRef) -> bool {
        self.owner.ptr_eq(other)
    }

    pub(super) fn address(self) -> usize {
        self.owner.as_ptr().addr()
    }
}

pub(super) struct JoinedFragmentMagicProjection<'backing> {
    pub(super) identity: &'backing Ref,
    pub(super) payload: &'backing MagicPayload,
}

/// Numeric-only result of joining one local MagicRef manifest locus.
///
/// The exact manifest join and VM provenance check happen before construction.
/// This value carries no `Ref`, `MagicPayload`, domain, owner, lease, save,
/// recovery, or materialization authority.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct JoinedFragmentLocalMagicIdentity {
    payload: ValidatedLocalIdentityPayload,
}

impl JoinedFragmentLocalMagicIdentity {
    pub(super) fn into_payload(self) -> ValidatedLocalIdentityPayload {
        self.payload
    }
}

/// Borrowed scalar shell of one exact manifest-joined External identity.
///
/// The private owner and its `ExternalNodeLease` remain in the Fragment
/// manifest. This view cannot outlive that owner and carries no owner, lease,
/// clone, route, or registry operation. A strict source guard confines its
/// complete borrowed scalar projection to the Store semantic kernel.
pub(super) struct JoinedFragmentExternalIdentitySemantic<'backing> {
    owner: &'backing FragmentExternalIdentityOwner,
    vm: &'backing VmIdentityDomain,
}

impl<'backing> JoinedFragmentExternalIdentitySemantic<'backing> {
    pub(super) fn flat_copy_words(&self) -> u64 {
        match self.owner {
            FragmentExternalIdentityOwner::Ref(value) => value.beam_heap_words(),
            FragmentExternalIdentityOwner::Port(value) => value.beam_heap_words(),
            FragmentExternalIdentityOwner::Pid(value) => value.beam_heap_words(),
        }
    }

    fn new(owner: &'backing FragmentExternalIdentityOwner, vm: &'backing VmIdentityDomain) -> Self {
        Self { owner, vm }
    }

    pub(super) fn with_parts<R>(
        &self,
        f: impl FnOnce(
            ObjectKind,
            &erly_symbols::Atom,
            u32,
            JoinedFragmentExternalIdentityNumericRef<'_>,
        ) -> R,
    ) -> R {
        match self.owner {
            FragmentExternalIdentityOwner::Ref(identity) => {
                identity.with_erly_parts(|node, creation, ids| {
                    f(
                        ObjectKind::Ref,
                        node,
                        creation,
                        JoinedFragmentExternalIdentityNumericRef::Ref(ids),
                    )
                })
            }
            FragmentExternalIdentityOwner::Port(identity) => {
                identity.with_erly_parts(|node, id, creation| {
                    f(
                        ObjectKind::Port,
                        node,
                        creation,
                        JoinedFragmentExternalIdentityNumericRef::Port(id),
                    )
                })
            }
            FragmentExternalIdentityOwner::Pid(identity) => {
                identity.with_erly_parts(|node, id, serial, creation| {
                    f(
                        ObjectKind::Pid,
                        node,
                        creation,
                        JoinedFragmentExternalIdentityNumericRef::Pid { id, serial },
                    )
                })
            }
        }
    }

    pub(super) fn kind(&self) -> ObjectKind {
        self.owner.kind()
    }

    pub(super) fn with_local_node_creation<R>(
        &self,
        f: impl FnOnce(&erly_symbols::Atom, u32) -> R,
    ) -> R {
        self.vm
            .with_wire_identity(|wire| f(wire.atom(), wire.creation()))
    }
}

#[derive(Clone, Copy)]
pub(super) enum JoinedFragmentExternalIdentityNumericRef<'backing> {
    Ref(&'backing [u32]),
    Port(u64),
    Pid { id: u32, serial: u32 },
}

/// Move-only whole-owner handoff for Fragment-to-B5 copy and consuming
/// `OwnedTerm` visitation.
pub(super) enum B5ExternalIdentityHandoff {
    Ref(Ref),
    Port(Port),
    Pid(Pid),
}

/// Why a joined MagicRef locus cannot become one local semantic shell.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum JoinedFragmentLocalMagicIdentityRejection {
    Manifest(FragmentBuildRejection),
    ExternalIdentityProvenance,
    ForeignVm,
}

pub(super) struct FragmentDetachManifestPreparation {
    domain: FragmentVmDomain,
    entries: super::structural_fragment::FragmentIntoIter<RegionSetDetachBinaryManifestEntry>,
    allocator: dreamvm_alloc::OriginAllocator,
    builder: Option<crate::external_manifest::ManifestBuilder<FragmentLeaseCarrier>>,
    pending_entry: Option<RegionSetDetachBinaryManifestEntry>,
    failed_carrier: Option<FragmentLeaseCarrier>,
    ordinal: usize,
    phase: FragmentDetachManifestPhase,
}

enum FragmentDetachManifestPhase {
    Begin,
    Entries,
    Seal,
    Complete,
}

pub(super) struct FragmentDetachManifestStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<FragmentDetachManifestProgress, FragmentBuildRejection>,
}

pub(super) enum FragmentDetachManifestProgress {
    Pending,
    Ready(LocalFragmentManifest),
}

impl FragmentDetachManifestPreparation {
    pub(super) fn advance(&mut self, budget: usize) -> FragmentDetachManifestStep {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self.advance_one() {
                Ok(None) => {}
                Ok(Some(manifest)) => {
                    return FragmentDetachManifestStep {
                        work_performed,
                        result: Ok(FragmentDetachManifestProgress::Ready(manifest)),
                    };
                }
                Err(error) => {
                    return FragmentDetachManifestStep {
                        work_performed,
                        result: Err(error),
                    };
                }
            }
        }
        FragmentDetachManifestStep {
            work_performed,
            result: Ok(FragmentDetachManifestProgress::Pending),
        }
    }

    fn advance_one(&mut self) -> Result<Option<LocalFragmentManifest>, FragmentBuildRejection> {
        // The original owner admission lock covers each mutation, and is
        // released before yielding. Close can refuse a later entry or seal;
        // no second permit or publication registry is introduced.
        let admission = self
            .domain
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        if !self.domain.0.vm.accepts_fragment_publication() {
            return Err(FragmentBuildRejection::VmTerminal);
        }
        match self.phase {
            FragmentDetachManifestPhase::Begin => {
                self.builder = Some(
                    self.domain
                        .0
                        .manifest
                        .begin_manifest_in::<FragmentLeaseCarrier>(self.allocator.clone())
                        .map_err(FragmentBuildRejection::ManifestDomain)?,
                );
                self.phase = FragmentDetachManifestPhase::Entries;
            }
            FragmentDetachManifestPhase::Entries => {
                let Some(entry) = self.entries.next() else {
                    self.phase = FragmentDetachManifestPhase::Seal;
                    return Ok(None);
                };
                self.pending_entry = Some(entry);
                let owner_generation = self
                    .domain
                    .0
                    .vm
                    .mint_fragment_generation()
                    .map(ExternalOwnerGeneration::new)
                    .map_err(fragment_generation_rejection)?;
                let entry = self
                    .pending_entry
                    .as_mut()
                    .expect("current manifest entry is retained");
                let kind = match entry
                    .owner
                    .0
                    .as_mut()
                    .expect("prepared entry retains its contained owner")
                {
                    FragmentLeaseOwner::Binary(_) => ExternalLeaseKind::Binary,
                    FragmentLeaseOwner::Resource(carriers) => {
                        assert_eq!(
                            carriers.len(),
                            1,
                            "one Resource locus owns one manifest entry"
                        );
                        ExternalLeaseKind::Resource
                    }
                    FragmentLeaseOwner::Magic(carriers) => {
                        let [carrier] = &mut **carriers else {
                            panic!("one MagicRef locus owns one manifest entry");
                        };
                        carrier.identity = carrier
                            .identity
                            .retained_in(&self.domain.0.vm)
                            .map_err(|_| FragmentBuildRejection::ManifestStorage)?;
                        ExternalLeaseKind::Magic
                    }
                    FragmentLeaseOwner::ExternalIdentity(carriers) => {
                        let [carrier] = &mut **carriers else {
                            panic!("one external identity locus owns one manifest entry");
                        };
                        *carrier = carrier.clone_exact().retained_in(&self.domain.0.vm)?;
                        ExternalLeaseKind::ExternalIdentity
                    }
                    FragmentLeaseOwner::PersistentMap(_) => ExternalLeaseKind::PersistentMap,
                };
                let entry = self
                    .pending_entry
                    .take()
                    .expect("retained entry is qualified");
                let carrier = FragmentLeaseCarrier {
                    owner: entry.owner,
                    owner_generation,
                    segment: entry.segment,
                    lease_word_offset: entry.lease_word_offset,
                };
                let metadata = ManifestLeaseMetadata::new(
                    kind,
                    owner_generation,
                    ManifestSegment::new(entry.segment.get() - 1),
                );
                let id = match self
                    .builder
                    .as_mut()
                    .expect("manifest builder is admitted")
                    .acquire(metadata, carrier)
                {
                    Ok(id) => id,
                    Err(failure) => {
                        let error = match failure.reason() {
                            ManifestAcquireFailure::EntryLimit
                            | ManifestAcquireFailure::Storage => {
                                FragmentBuildRejection::ManifestStorage
                            }
                        };
                        self.failed_carrier = Some(failure.into_carrier());
                        return Err(error);
                    }
                };
                let expected = u32::try_from(self.ordinal)
                    .ok()
                    .and_then(|index| index.checked_add(1))
                    .and_then(NonZeroU32::new)
                    .ok_or(FragmentBuildRejection::ManifestStorage)?;
                if id.get() != expected {
                    return Err(FragmentBuildRejection::ManifestStorage);
                }
                self.ordinal += 1;
            }
            FragmentDetachManifestPhase::Seal => {
                let manifest = LocalFragmentManifest {
                    inner: self
                        .builder
                        .take()
                        .expect("manifest builder is retained")
                        .seal(),
                };
                self.phase = FragmentDetachManifestPhase::Complete;
                return Ok(Some(manifest));
            }
            FragmentDetachManifestPhase::Complete => unreachable!("manifest preparation completed"),
        }
        Ok(None)
    }
}

fn fragment_generation_rejection(error: FragmentGenerationMintError) -> FragmentBuildRejection {
    match error {
        FragmentGenerationMintError::Terminal => FragmentBuildRejection::VmTerminal,
        FragmentGenerationMintError::Exhausted => FragmentBuildRejection::GenerationExhausted,
    }
}

#[derive(Clone, Copy)]
enum FragmentManifestValidationPhase {
    Reserve,
    Initialize,
    Projections,
    Unused(usize),
}

struct FragmentManifestValidation {
    cursor: super::structural_fragment::FragmentManifestCursor,
    seen: Vec<bool>,
    rejection: Option<FragmentBuildRejection>,
    phase: FragmentManifestValidationPhase,
}

impl FragmentManifestValidation {
    fn new(backing: &FragmentBackingV1) -> Self {
        Self {
            cursor: backing.manifest_cursor(),
            seen: Vec::new(),
            rejection: None,
            phase: FragmentManifestValidationPhase::Reserve,
        }
    }

    fn advance_one(
        &mut self,
        backing: &FragmentBackingV1,
        manifest: &LocalFragmentManifest,
        vm: &VmIdentityDomain,
    ) -> Result<bool, FragmentBuildRejection> {
        match self.phase {
            FragmentManifestValidationPhase::Reserve => {
                #[cfg(test)]
                if MANIFEST_JOIN_STORAGE_FAULT.with(|armed| armed.replace(false)) {
                    return Err(FragmentBuildRejection::ManifestStorage);
                }
                self.seen
                    .try_reserve_exact(manifest.inner.len())
                    .map_err(|_| FragmentBuildRejection::ManifestStorage)?;
                self.phase = FragmentManifestValidationPhase::Initialize;
            }
            FragmentManifestValidationPhase::Initialize => {
                if self.seen.len() < manifest.inner.len() {
                    self.seen.push(false);
                } else {
                    self.phase = FragmentManifestValidationPhase::Projections;
                }
            }
            FragmentManifestValidationPhase::Projections => {
                use super::structural_fragment::FragmentManifestProgress;
                let step = self.cursor.advance(backing, 1);
                debug_assert_eq!(step.work_performed, 1);
                match step
                    .result
                    .map_err(|_| FragmentBuildRejection::ManifestLocus)?
                {
                    FragmentManifestProgress::Pending => {}
                    FragmentManifestProgress::Projection(root, projection) => {
                        validate_fragment_manifest_projection(
                            backing,
                            manifest,
                            vm,
                            root,
                            projection,
                            &mut self.seen,
                            &mut self.rejection,
                        );
                    }
                    FragmentManifestProgress::Done => {
                        if let Some(error) = self.rejection {
                            return Err(error);
                        }
                        self.phase = FragmentManifestValidationPhase::Unused(0);
                    }
                }
            }
            FragmentManifestValidationPhase::Unused(index) => {
                if let Some(seen) = self.seen.get(index) {
                    if !*seen {
                        return Err(FragmentBuildRejection::ManifestUnusedLease);
                    }
                    self.phase = FragmentManifestValidationPhase::Unused(index + 1);
                } else {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[derive(Clone, Copy, Default)]
struct FragmentLocalAccounting {
    backing_requested_bytes: u64,
    backing_requested_allocations: u64,
    manifest_requested_bytes: u64,
    manifest_requested_allocations: u64,
    manifest_retained_binary_bytes: u64,
}

enum FragmentLocalPreparationPhase {
    Domain,
    Backing,
    Accounting,
    Entries(usize),
    Validate,
    Admit,
    Complete,
}

pub(super) struct FragmentLocalPreparationSession {
    domain: FragmentVmDomain,
    backing: Option<super::structural_fragment::FragmentBackingPreparationSession>,
    parts: Option<super::structural_fragment::FragmentProofParts>,
    storage: Option<FragmentBackingV1>,
    roots: Option<ValidatedFragmentRootTable>,
    manifest: Option<LocalFragmentManifest>,
    validation: Option<FragmentManifestValidation>,
    accounting: FragmentLocalAccounting,
    phase: FragmentLocalPreparationPhase,
}

pub(super) struct FragmentLocalPreparationStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<Option<LocalFragmentBuilding>, FragmentBuildRejection>,
}

impl FragmentLocalPreparationSession {
    pub(super) fn advance(&mut self, budget: usize) -> FragmentLocalPreparationStep {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self.advance_one() {
                Ok(None) => {}
                result => {
                    return FragmentLocalPreparationStep {
                        work_performed,
                        result,
                    };
                }
            }
        }
        FragmentLocalPreparationStep {
            work_performed,
            result: Ok(None),
        }
    }

    fn advance_one(&mut self) -> Result<Option<LocalFragmentBuilding>, FragmentBuildRejection> {
        let manifest = self
            .manifest
            .as_ref()
            .expect("local preparation retains manifest");
        match self.phase {
            FragmentLocalPreparationPhase::Domain => {
                if !manifest.domain().same_domain(&self.domain.0.manifest) {
                    return Err(FragmentBuildRejection::ManifestDomainMismatch);
                }
                self.phase = if self.parts.is_some() {
                    FragmentLocalPreparationPhase::Accounting
                } else {
                    FragmentLocalPreparationPhase::Backing
                };
            }
            FragmentLocalPreparationPhase::Backing => {
                use super::structural_fragment::FragmentBackingPreparationProgress;
                let step = self
                    .backing
                    .as_mut()
                    .expect("local proof preparation is pending")
                    .advance(1);
                debug_assert_eq!(step.work_performed, 1);
                match step.result.map_err(FragmentBuildRejection::Backing)? {
                    FragmentBackingPreparationProgress::Pending => {}
                    FragmentBackingPreparationProgress::Ready(parts) => {
                        self.parts = Some(parts);
                        self.backing = None;
                        self.phase = FragmentLocalPreparationPhase::Accounting;
                    }
                }
            }
            FragmentLocalPreparationPhase::Accounting => {
                let report = self
                    .parts
                    .as_ref()
                    .expect("local backing is prepared")
                    .retained_backing_report()
                    .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                self.accounting.backing_requested_bytes = report.requested_bytes();
                self.accounting.backing_requested_allocations = report.requested_allocations();
                let report = manifest
                    .inner
                    .retained_storage_report()
                    .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                self.accounting.manifest_requested_bytes = report.requested_bytes;
                self.accounting.manifest_requested_allocations = report.requested_allocations;
                self.phase = FragmentLocalPreparationPhase::Entries(0);
            }
            FragmentLocalPreparationPhase::Entries(index) => {
                if index < manifest.inner.len() {
                    let id = u32::try_from(index)
                        .ok()
                        .and_then(|index| index.checked_add(1))
                        .and_then(NonZeroU32::new)
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    let lease = manifest
                        .inner
                        .lease(ManifestLeaseId::from_raw_for_fragment_join(id))
                        .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
                    let owner = &lease.carrier().owner;
                    let (bytes, allocations) = owner
                        .retained_nested_storage_report()
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    self.accounting.manifest_requested_bytes = self
                        .accounting
                        .manifest_requested_bytes
                        .checked_add(bytes)
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    self.accounting.manifest_requested_allocations = self
                        .accounting
                        .manifest_requested_allocations
                        .checked_add(allocations)
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    if let Some(owner) = owner.binary_owner() {
                        self.accounting.manifest_retained_binary_bytes = self
                            .accounting
                            .manifest_retained_binary_bytes
                            .checked_add(
                                u64::try_from(owner.retained_byte_charge())
                                    .map_err(|_| FragmentBuildRejection::AccountingOverflow)?,
                            )
                            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    }
                    self.phase = FragmentLocalPreparationPhase::Entries(index + 1);
                } else {
                    self.accounting
                        .backing_requested_bytes
                        .checked_add(self.accounting.manifest_requested_bytes)
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    self.accounting
                        .backing_requested_allocations
                        .checked_add(self.accounting.manifest_requested_allocations)
                        .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                    let (storage, roots) = self
                        .parts
                        .take()
                        .expect("qualified parts are retained")
                        .into_parts();
                    self.validation = Some(FragmentManifestValidation::new(&storage));
                    self.storage = Some(storage);
                    self.roots = Some(roots);
                    self.phase = FragmentLocalPreparationPhase::Validate;
                }
            }
            FragmentLocalPreparationPhase::Validate => {
                if self
                    .validation
                    .as_mut()
                    .expect("manifest validation is pending")
                    .advance_one(
                        self.storage.as_ref().expect("local storage is retained"),
                        manifest,
                        &self.domain.0.vm,
                    )?
                {
                    self.validation = None;
                    self.phase = FragmentLocalPreparationPhase::Admit;
                }
            }
            FragmentLocalPreparationPhase::Admit => return self.admit().map(Some),
            FragmentLocalPreparationPhase::Complete => unreachable!("local preparation completed"),
        }
        Ok(None)
    }
}

impl Drop for FragmentLocalPreparationSession {
    fn drop(&mut self) {
        if let Some(manifest) = self.manifest.take() {
            manifest.retire();
        }
    }
}

fn validate_fragment_manifest_projection(
    backing: &FragmentBackingV1,
    manifest: &LocalFragmentManifest,
    vm: &VmIdentityDomain,
    resolved: ResolvedFragmentRoot,
    projection: FragmentManifestProjection<'_>,
    seen: &mut [bool],
    rejection: &mut Option<FragmentBuildRejection>,
) {
    if rejection.is_some() {
        return;
    }
    if let FragmentManifestProjection::Binary(FragmentBinaryProjection::Alias {
        kind,
        bit_len,
        bit_start,
        carrier,
    }) = projection
    {
        let alias_result = (|| {
            let carrier_root = backing
                .resolve_reference(carrier)
                .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
            let FragmentBinaryProjection::Leased {
                lease_id,
                lease_word_offset,
                ..
            } = backing
                .binary_projection(carrier_root)
                .map_err(|_| FragmentBuildRejection::ManifestLocus)?
            else {
                return Err(FragmentBuildRejection::ManifestLocus);
            };
            let id = ManifestLeaseId::from_raw_for_fragment_join(lease_id);
            let entry = manifest
                .inner
                .lease(id)
                .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
            let carrier_owner = entry.carrier();
            let metadata = entry.metadata();
            if entry.id().get() != lease_id
                || metadata.kind() != ExternalLeaseKind::Binary
                || metadata.owner_generation() != carrier_owner.owner_generation
                || metadata.segment().get() != carrier_root.segment() - 1
            {
                return Err(FragmentBuildRejection::ManifestMetadata);
            }
            if carrier_owner.segment.get() != carrier_root.segment()
                || carrier_owner.lease_word_offset.get() != lease_word_offset
            {
                return Err(FragmentBuildRejection::ManifestLocus);
            }
            let owner = carrier_owner
                .owner
                .binary_owner()
                .ok_or(FragmentBuildRejection::ManifestMetadata)?;
            validate_fragment_binary_window(owner, kind, bit_len, bit_start)
        })();
        if let Err(error) = alias_result {
            *rejection = Some(error);
        }
        return;
    }
    let (lease_id, lease_word_offset, expected_kind, binary_window, external_identity_kind) =
        match projection {
            FragmentManifestProjection::Binary(FragmentBinaryProjection::Inline { .. }) => {
                return;
            }
            FragmentManifestProjection::Binary(FragmentBinaryProjection::Leased {
                kind,
                bit_len,
                bit_start,
                lease_id,
                lease_word_offset,
            }) => (
                lease_id,
                lease_word_offset,
                ExternalLeaseKind::Binary,
                Some((kind, bit_len, bit_start)),
                None,
            ),
            FragmentManifestProjection::Binary(FragmentBinaryProjection::Alias { .. }) => {
                unreachable!("binary aliases were validated without marking a manifest entry")
            }
            FragmentManifestProjection::Resource(projection) => (
                projection.lease_id,
                projection.lease_word_offset.get(),
                ExternalLeaseKind::Resource,
                None,
                None,
            ),
            FragmentManifestProjection::Magic(projection) => (
                projection.lease_id,
                projection.lease_word_offset.get(),
                ExternalLeaseKind::Magic,
                None,
                None,
            ),
            FragmentManifestProjection::ExternalIdentity(projection) => (
                projection.lease_id,
                projection.lease_word_offset.get(),
                ExternalLeaseKind::ExternalIdentity,
                None,
                Some(projection.kind),
            ),
            FragmentManifestProjection::PersistentMap(projection) => (
                projection.lease_id,
                projection.lease_word_offset.get(),
                ExternalLeaseKind::PersistentMap,
                None,
                None,
            ),
        };
    let Some(index) = usize::try_from(lease_id.get() - 1).ok() else {
        *rejection = Some(FragmentBuildRejection::ManifestLeaseId);
        return;
    };
    let Some(mark) = seen.get_mut(index) else {
        *rejection = Some(FragmentBuildRejection::ManifestLeaseId);
        return;
    };
    if core::mem::replace(mark, true) {
        *rejection = Some(FragmentBuildRejection::ManifestDuplicateLease);
        return;
    }
    let manifest_id = ManifestLeaseId::from_raw_for_fragment_join(lease_id);
    let Some(entry) = manifest.inner.lease(manifest_id) else {
        *rejection = Some(FragmentBuildRejection::ManifestLeaseId);
        return;
    };
    let carrier = entry.carrier();
    let metadata = entry.metadata();
    if entry.id().get() != lease_id
        || metadata.kind() != expected_kind
        || metadata.owner_generation() != carrier.owner_generation
        || metadata.segment().get() != resolved.segment() - 1
    {
        *rejection = Some(FragmentBuildRejection::ManifestMetadata);
        return;
    }
    if carrier.segment.get() != resolved.segment()
        || carrier.lease_word_offset.get() != lease_word_offset
    {
        *rejection = Some(FragmentBuildRejection::ManifestLocus);
        return;
    }
    match binary_window {
        Some((kind, bit_len, bit_start)) => {
            let Some(owner) = carrier.owner.binary_owner() else {
                *rejection = Some(FragmentBuildRejection::ManifestMetadata);
                return;
            };
            if let Err(error) = validate_fragment_binary_window(owner, kind, bit_len, bit_start) {
                *rejection = Some(error);
            }
        }
        None => {
            let correct_owner = match expected_kind {
                ExternalLeaseKind::Resource => carrier.owner.resource_owner().is_some(),
                ExternalLeaseKind::Magic => carrier.owner.magic_owner().is_some_and(|owner| {
                    owner
                        .identity
                        .internal_domain()
                        .is_none_or(|source| source.same_vm(vm))
                }),
                ExternalLeaseKind::ExternalIdentity => carrier
                    .owner
                    .external_identity_owner()
                    .is_some_and(|owner| {
                        external_identity_kind == Some(owner.kind())
                            && match owner {
                                FragmentExternalIdentityOwner::Ref(identity) => {
                                    identity.internal_domain().is_none()
                                }
                                FragmentExternalIdentityOwner::Port(identity) => {
                                    identity.internal_domain().is_none()
                                }
                                FragmentExternalIdentityOwner::Pid(identity) => {
                                    identity.internal_domain().is_none()
                                }
                            }
                    }),
                ExternalLeaseKind::PersistentMap => carrier
                    .owner
                    .persistent_map_owner()
                    .is_some_and(|owner| owner.belongs_to_vm(vm)),
                _ => false,
            };
            if !correct_owner {
                *rejection = Some(FragmentBuildRejection::ManifestMetadata);
            }
        }
    }
}

impl FragmentLocalPreparationSession {
    fn admit(&mut self) -> Result<LocalFragmentBuilding, FragmentBuildRejection> {
        let FragmentLocalAccounting {
            backing_requested_bytes,
            backing_requested_allocations,
            manifest_requested_bytes,
            manifest_requested_allocations,
            manifest_retained_binary_bytes,
        } = self.accounting;
        let admission_open = self
            .domain
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        let generation = match self.domain.0.vm.mint_fragment_generation() {
            Ok(generation) => FragmentOwnerGeneration(generation),
            Err(FragmentGenerationMintError::Terminal) => {
                return Err(FragmentBuildRejection::VmTerminal);
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                return Err(FragmentBuildRejection::GenerationExhausted);
            }
        };
        if !try_add(
            &self.domain.0.counters.live_backing_requested_allocations,
            backing_requested_allocations,
        ) {
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.domain.0.counters.live_backing_requested_bytes,
            backing_requested_bytes,
        ) {
            subtract(
                &self.domain.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.domain.0.counters.live_manifest_requested_allocations,
            manifest_requested_allocations,
        ) {
            subtract(
                &self.domain.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.domain.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.domain.0.counters.live_manifest_requested_bytes,
            manifest_requested_bytes,
        ) {
            subtract(
                &self.domain.0.counters.live_manifest_requested_allocations,
                manifest_requested_allocations,
                "Fragment manifest allocation rollback",
            );
            subtract(
                &self.domain.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.domain.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.domain.0.counters.live_manifest_retained_binary_bytes,
            manifest_retained_binary_bytes,
        ) {
            subtract(
                &self.domain.0.counters.live_manifest_requested_bytes,
                manifest_requested_bytes,
                "Fragment manifest byte rollback",
            );
            subtract(
                &self.domain.0.counters.live_manifest_requested_allocations,
                manifest_requested_allocations,
                "Fragment manifest allocation rollback",
            );
            subtract(
                &self.domain.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.domain.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        increment(
            &self.domain.0.counters.live_registrations,
            "Fragment registration",
        );
        #[cfg(any(test, feature = "test-observability"))]
        increment(&self.domain.0.counters.builds, "Fragment build");
        drop(admission_open);

        let root_group = RootGroup::mint(
            &self.domain,
            generation,
            self.roots.take().expect("qualified roots are retained"),
        );
        let fragment_storage = self.storage.take().expect("qualified storage is retained");
        let manifest = self
            .manifest
            .take()
            .expect("qualified manifest is retained");
        let registration = FragmentRegistration {
            domain: self.domain.clone(),
            backing_requested_bytes,
            backing_requested_allocations,
            manifest_requested_bytes,
            manifest_requested_allocations,
            manifest_retained_binary_bytes,
        };
        let building = LocalFragmentBuilding {
            backing: SealedFragmentBacking {
                fragment_storage,
                root_group,
                manifest: Some(manifest),
                module_literal_map_lineage: None,
                detached_module_literal_origins: Box::<[DetachedModuleLiteralOrigin]>::default()
                    .into(),
                activated_module_literal_origin: None,
                registration,
            },
            _thread_bound: PhantomData,
        };
        self.phase = FragmentLocalPreparationPhase::Complete;
        #[cfg(test)]
        // The unpublished owner now holds the manifest, structural storage,
        // and live registration. Unwind here exercises their real Drop chain.
        inject_post_join_lifecycle_fault();
        Ok(building)
    }
}

fn validate_fragment_binary_window(
    owner: &BinaryOwnerLease,
    kind: ObjectKind,
    bit_len: u64,
    bit_start: u64,
) -> Result<(), FragmentBuildRejection> {
    owner
        .validate()
        .map_err(|_| FragmentBuildRejection::BinaryManifestOwner)?;
    let accessible_bits = owner
        .accessible_bit_len()
        .ok_or(FragmentBuildRejection::BinaryManifestOwner)?;
    let end = bit_start
        .checked_add(bit_len)
        .ok_or(FragmentBuildRejection::BinaryManifestWindow)?;
    let small_is_exact_forced = bit_len > 512
        || owner.is_iovec_copied()
        || (owner.is_forced_retained() && bit_start == 0 && bit_len == accessible_bits);
    if end > accessible_bits
        || !small_is_exact_forced
        || (kind == ObjectKind::Binary && !bit_len.is_multiple_of(8))
    {
        return Err(FragmentBuildRejection::BinaryManifestWindow);
    }
    Ok(())
}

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
    selector: u64,
}

impl RootId {
    const INTERNAL_SELECTOR_MASK: u64 = 1_u64 << 63;

    fn declared_selector(ordinal: NonZeroU32) -> u64 {
        Self::INTERNAL_SELECTOR_MASK | u64::from(ordinal.get())
    }

    fn declared_ordinal(&self) -> Option<NonZeroU32> {
        (self.selector & Self::INTERNAL_SELECTOR_MASK != 0)
            .then(|| NonZeroU32::new(self.selector as u32))
            .flatten()
    }

    fn internal_location(&self) -> Option<super::FragmentRootLocation> {
        (self.selector & Self::INTERNAL_SELECTOR_MASK == 0)
            .then(|| super::FragmentRootLocation::from_same_backing_selector(self.selector))
            .flatten()
    }

    pub(super) fn same_identity(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.domain, &other.domain)
            && self.generation == other.generation
            && self.selector == other.selector
    }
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

    fn root_id(&self, index: usize) -> Option<RootId> {
        let ordinal = u32::try_from(index.checked_add(1)?)
            .ok()
            .and_then(NonZeroU32::new)?;
        (ordinal <= self.roots.count()).then(|| RootId {
            domain: self.domain.clone(),
            generation: self.generation,
            selector: RootId::declared_selector(ordinal),
        })
    }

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
        if let Some(ordinal) = root.declared_ordinal() {
            self.roots
                .location(ordinal)
                .ok_or(RootResolutionRejection::UnknownRoot)
        } else {
            root.internal_location()
                .ok_or(RootResolutionRejection::InvalidTarget)
        }
    }
}

impl fmt::Debug for RootGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RootGroup(..)")
    }
}

/// Stable identity fields carried beside one unique Fragment transfer.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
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

/// Why a Fragment protocol domain or build could not be created.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FragmentBuildRejection {
    /// The manifest protocol domain belongs to another VM.
    ManifestVmMismatch,
    /// The supplied manifest came from another protocol domain.
    ManifestDomainMismatch,
    /// An external-owner shell names no manifest entry.
    ManifestLeaseId,
    /// Two distinct external-owner loci name the same manifest entry.
    ManifestDuplicateLease,
    /// A manifest entry is not named by exactly one external-owner locus.
    ManifestUnusedLease,
    /// Lease family, generation, or segment metadata disagrees.
    ManifestMetadata,
    /// The carrier does not name the shell's exact lease-ID word.
    ManifestLocus,
    /// The leased window is outside its owner or violates small-value policy.
    BinaryManifestWindow,
    /// The frozen binary owner no longer validates exactly.
    BinaryManifestOwner,
    /// Join scratch storage could not be reserved exactly.
    ManifestStorage,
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
    /// The external-manifest domain could not mint a new local manifest.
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
            Self::ManifestLeaseId => {
                formatter.write_str("Fragment external-owner shell names no manifest entry")
            }
            Self::ManifestDuplicateLease => formatter
                .write_str("distinct Fragment external-owner loci share one manifest entry"),
            Self::ManifestUnusedLease => {
                formatter.write_str("Fragment manifest entry has no exact shell locus")
            }
            Self::ManifestMetadata => {
                formatter.write_str("Fragment manifest metadata is not exact")
            }
            Self::ManifestLocus => {
                formatter.write_str("Fragment manifest carrier locus is not exact")
            }
            Self::BinaryManifestWindow => {
                formatter.write_str("Fragment binary window is not canonical for its owner")
            }
            Self::BinaryManifestOwner => {
                formatter.write_str("Fragment binary owner capability is invalid")
            }
            Self::ManifestStorage => {
                formatter.write_str("Fragment manifest validation could not reserve storage")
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
}

/// Why the private B5 heap-copy admission rejected a consumed transfer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FragmentHeapCopyAdmissionRejection {
    Binding(FragmentHeapCopyBindingRejection),
    SourceVmMismatch,
    SourceVmTerminal,
    LiteralAreaAdmissionOverflow,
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

/// Why one consuming unique-Fragment publication did not produce owned terms.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedTermPublicationRejection {
    /// The unique backing could not enter shared immutable authority.
    Share(FragmentShareRejection),
    /// The complete exported-root capability cohort could not be published.
    Roots(SharedRootPublicationRejection),
}

impl fmt::Display for OwnedTermPublicationRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Share(rejection) => write!(formatter, "{rejection}"),
            Self::Roots(rejection) => write!(formatter, "{rejection}"),
        }
    }
}

impl std::error::Error for OwnedTermPublicationRejection {}

/// Why owned values could not form one atomic resident cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedTermCohortRejection {
    /// A resident commit must publish at least one value.
    Empty,
    /// Compound values did not all originate from one immutable backing.
    MultipleFragmentBackings,
    /// Exact retained cohort storage could not be reserved.
    Storage,
}

impl fmt::Display for OwnedTermCohortRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::Empty => "an owned-term cohort cannot be empty",
            Self::MultipleFragmentBackings => {
                "an owned-term cohort cannot span immutable Fragment backings"
            }
            Self::Storage => "exact owned-term cohort storage is unavailable",
        })
    }
}

impl std::error::Error for OwnedTermCohortRejection {}

/// Preparation failure before an owned term can enter one process heap.
#[doc(hidden)]
#[derive(Debug)]
pub enum OwnedTermInstallPreparationRejection<ResolveError> {
    /// Destination atom resolution or admission failed.
    AtomResolution(ResolveError),
    /// The resolver returned an index for a different canonical atom.
    AtomIdentityMismatch,
    /// The destination atom index does not fit the execution-word payload.
    AtomIndex(ExecutionWordError),
}

/// Preparation failure before one owned-term cohort enters a process heap.
#[doc(hidden)]
#[derive(Debug)]
pub enum OwnedTermCohortPreparationRejection<ResolveError> {
    /// Destination atom resolution or admission failed.
    AtomResolution(ResolveError),
    /// The resolver returned an index for a different canonical atom.
    AtomIdentityMismatch,
    /// A destination atom index does not fit the execution-word payload.
    AtomIndex(ExecutionWordError),
    /// A retained shared root lost its exact backing qualification.
    InvalidSharedRoot,
    /// Exact cohort preparation storage could not be reserved.
    Storage,
}

/// Preparation failure before independently backed owned values enter one
/// process heap transaction.
#[doc(hidden)]
#[derive(Debug)]
pub enum OwnedTermImportBatchPreparationRejection<ResolveError> {
    /// A destination import must publish at least one value.
    Empty,
    /// Destination atom resolution or admission failed.
    AtomResolution(ResolveError),
    /// The resolver returned an index for a different canonical atom.
    AtomIdentityMismatch,
    /// A destination atom index does not fit the execution-word payload.
    AtomIndex(ExecutionWordError),
    /// A retained shared root lost its exact backing qualification.
    InvalidSharedRoot,
    /// Exact role, backing, or root preparation storage could not be reserved.
    Storage,
}

/// Load-tolerant cold-path lifecycle and retained-storage observation.
///
/// Each relaxed counter is exact. A concurrent snapshot may span transitions,
/// so conservation equations across several fields require quiescence. The
/// live backing rows observe the same physical allocations owned by a
/// RegionSet payload; they are never additive to that owner's physical total.
#[cfg(any(test, feature = "test-observability"))]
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
    /// Sealed owners consumed into the private B5 heap-copy transit.
    pub transfers: u64,
    /// Destination admission attempts.
    pub admission_attempts: u64,
    /// Admissions that produced a pre-install candidate.
    pub admitted_candidates: u64,
    /// Cross-VM transfer rejections.
    pub transfer_vm_rejections: u64,
    /// Terminal destination-VM transfer rejections.
    pub transfer_vm_terminal_rejections: u64,
    /// Final owner retirements across every state.
    pub retirements: u64,
    /// Exact currently live Fragment owner registrations.
    pub live_registrations: u64,
    /// Requested bytes retained by currently registered structural backings.
    pub live_backing_requested_bytes: u64,
    /// Live allocations retained by currently registered structural backings.
    pub live_backing_requested_allocations: u64,
    /// Requested bytes retained by live external-manifest entry vectors.
    pub live_manifest_requested_bytes: u64,
    /// Live external-manifest entry-vector allocations.
    pub live_manifest_requested_allocations: u64,
    /// Semantic retained-binary byte charge across live manifest entries.
    pub live_manifest_retained_binary_bytes: u64,
}

struct FragmentDomainState {
    vm: VmIdentityDomain,
    manifest: ExternalManifestDomain,
    admission_open_atomic: std::sync::atomic::AtomicBool,
    admission_open: Mutex<bool>,
    counters: FragmentDomainCounters,
}

#[derive(Default)]
struct FragmentDomainCounters {
    #[cfg(any(test, feature = "test-observability"))]
    builds: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    seals: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    seal_vm_terminal_rejections: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    shares: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    share_vm_terminal_rejections: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    shared_root_publications: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    shared_root_capabilities: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    transfers: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    admission_attempts: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    admitted_candidates: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    transfer_vm_rejections: AtomicU64,
    #[cfg(any(test, feature = "test-observability"))]
    transfer_vm_terminal_rejections: AtomicU64,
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
    #[cfg(any(test, feature = "test-observability"))]
    retirements: AtomicU64,
    live_registrations: AtomicU64,
    live_backing_requested_bytes: AtomicU64,
    live_backing_requested_allocations: AtomicU64,
    live_manifest_requested_bytes: AtomicU64,
    live_manifest_requested_allocations: AtomicU64,
    live_manifest_retained_binary_bytes: AtomicU64,
}

#[cfg(not(any(test, feature = "test-observability")))]
const _: () = assert!(
    core::mem::size_of::<FragmentDomainCounters>() == 6 * core::mem::size_of::<AtomicU64>()
);

/// Cloneable handle to one VM's minimum Fragment protocol domain.
#[doc(hidden)]
#[derive(Clone)]
pub struct FragmentVmDomain(Arc<FragmentDomainState>);

impl FragmentVmDomain {
    /// Identity of the VM whose actual publication authority this retains.
    #[must_use]
    pub fn vm_identity_domain(&self) -> VmIdentityDomain {
        self.0.vm.clone()
    }

    #[inline]
    pub(super) fn validate_detach_publication(&self) -> Result<(), FragmentBuildRejection> {
        if !self.0.admission_open_atomic.load(Ordering::Acquire) {
            return Err(FragmentBuildRejection::DomainClosed);
        }
        if !self.0.vm.accepts_fragment_publication() {
            return Err(FragmentBuildRejection::VmTerminal);
        }
        Ok(())
    }

    pub(super) fn seal_region_set_detach(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        self.validate_detach_publication()?;
        let manifest = self.region_set_detach_manifest(entries)?;
        self.begin_local(proof, manifest)?.seal()
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_manifest_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        self.validate_detach_publication()?;
        drop(proof);
        drop(entries);
        Err(FragmentBuildRejection::ManifestStorage)
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_after_join_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        self.validate_detach_publication()?;
        let manifest = self.region_set_detach_manifest(entries)?;
        let building = self.begin_local(proof, manifest)?;
        building.retire();
        Err(FragmentBuildRejection::DomainClosed)
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_publication_fault(
        &self,
        proof: ValidatedFragmentStorageProof,
        entries: impl Into<super::structural_fragment::FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        self.validate_detach_publication()?;
        let manifest = self.region_set_detach_manifest(entries)?;
        self.begin_local(proof, manifest)?
            .seal_region_set_detach_with_fault()
    }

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
            .begin_manifest::<FragmentLeaseCarrier>()
            .map(|builder| LocalFragmentManifest {
                inner: builder.seal(),
            })
            .map_err(FragmentBuildRejection::ManifestDomain)
    }

    pub(super) fn start_region_set_detach_manifest(
        &self,
        entries: impl Into<FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> FragmentDetachManifestPreparation {
        let entries = entries.into();
        let allocator = entries.allocator();
        FragmentDetachManifestPreparation {
            domain: self.clone(),
            entries: entries.into_vec().into_iter(),
            allocator,
            builder: None,
            pending_entry: None,
            failed_carrier: None,
            ordinal: 0,
            phase: FragmentDetachManifestPhase::Begin,
        }
    }

    pub(super) fn region_set_detach_manifest(
        &self,
        entries: impl Into<FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<LocalFragmentManifest, FragmentBuildRejection> {
        let mut preparation = self.start_region_set_detach_manifest(entries);
        loop {
            match preparation.advance(usize::MAX).result? {
                FragmentDetachManifestProgress::Pending => {}
                FragmentDetachManifestProgress::Ready(manifest) => return Ok(manifest),
            }
        }
    }

    pub(super) fn module_literal_manifest(
        &self,
        entries: Box<[ModuleLiteralManifestEntry]>,
    ) -> Result<LocalFragmentManifest, FragmentBuildRejection> {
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
        let mut builder = self
            .0
            .manifest
            .begin_manifest_with_limit::<FragmentLeaseCarrier>(MAX_EXECUTION_EXTERNAL_OWNER_SLOT)
            .map_err(FragmentBuildRejection::ManifestDomain)?;
        for (ordinal, entry) in entries.into_vec().into_iter().enumerate() {
            let owner_generation = self
                .0
                .vm
                .mint_fragment_generation()
                .map(ExternalOwnerGeneration::new)
                .map_err(|error| match error {
                    FragmentGenerationMintError::Terminal => FragmentBuildRejection::VmTerminal,
                    FragmentGenerationMintError::Exhausted => {
                        FragmentBuildRejection::GenerationExhausted
                    }
                })?;
            let (owner, kind) = match entry.owner {
                ModuleLiteralManifestOwner::Binary(owner) => (
                    ContainedFragmentLeaseOwner::binary(owner),
                    ExternalLeaseKind::Binary,
                ),
                ModuleLiteralManifestOwner::ExternalIdentity(owner) => {
                    let owner = owner.retained_in(&self.0.vm)?;
                    let owner = exact_external_identity_owner_box(owner).map_err(|owner| {
                        drop(owner);
                        FragmentBuildRejection::ManifestStorage
                    })?;
                    (
                        ContainedFragmentLeaseOwner::external_identity(owner),
                        ExternalLeaseKind::ExternalIdentity,
                    )
                }
            };
            let carrier = FragmentLeaseCarrier {
                owner,
                owner_generation,
                segment: entry.segment,
                lease_word_offset: entry.lease_word_offset,
            };
            let metadata = ManifestLeaseMetadata::new(
                kind,
                owner_generation,
                ManifestSegment::new(entry.segment.get() - 1),
            );
            let id = builder.acquire(metadata, carrier).map_err(|failure| {
                let reason = match failure.reason() {
                    ManifestAcquireFailure::EntryLimit | ManifestAcquireFailure::Storage => {
                        FragmentBuildRejection::ManifestStorage
                    }
                };
                drop(failure.into_carrier());
                reason
            })?;
            let expected = u32::try_from(ordinal)
                .ok()
                .and_then(|ordinal| ordinal.checked_add(1))
                .and_then(NonZeroU32::new)
                .ok_or(FragmentBuildRejection::ManifestStorage)?;
            if id.get() != expected {
                return Err(FragmentBuildRejection::ManifestStorage);
            }
        }
        Ok(LocalFragmentManifest {
            inner: builder.seal(),
        })
    }

    #[cfg(test)]
    pub(super) fn begin_binary_source(
        &self,
        storage: BinaryStorage,
    ) -> Result<FragmentBinarySourceGroup, FragmentBinarySourceFailure> {
        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentBinarySourceFailure {
                storage,
                rejection: FragmentBinarySourceRejection::DomainClosed,
            });
        }
        let owner = BinaryOwnerLease::try_from_storage(storage).map_err(|failure| {
            FragmentBinarySourceFailure {
                storage: failure.storage,
                rejection: FragmentBinarySourceRejection::Owner(failure.rejection),
            }
        })?;
        let owner_generation = match self.0.vm.mint_fragment_external_owner_generation() {
            Ok(generation) => generation,
            Err(FragmentGenerationMintError::Terminal) => {
                return Err(FragmentBinarySourceFailure {
                    storage: owner.into_fragment_source_storage(),
                    rejection: FragmentBinarySourceRejection::VmTerminal,
                });
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                return Err(FragmentBinarySourceFailure {
                    storage: owner.into_fragment_source_storage(),
                    rejection: FragmentBinarySourceRejection::GenerationExhausted,
                });
            }
        };
        Ok(FragmentBinarySourceGroup {
            owner: ContainedFragmentLeaseOwner::binary(owner),
            owner_generation,
            domain: Arc::downgrade(&self.0),
        })
    }

    #[cfg(test)]
    pub(super) fn begin_resource_source(
        &self,
        resource: ResourceRef,
    ) -> Result<FragmentResourceSourceGroup, FragmentResourceSourceFailure> {
        let resource = ContainedResourceRef::new(resource);
        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentResourceSourceFailure {
                resource,
                rejection: FragmentResourceSourceRejection::DomainClosed,
            });
        }
        let owner_generation = match self.0.vm.mint_fragment_external_owner_generation() {
            Ok(generation) => generation,
            Err(FragmentGenerationMintError::Terminal) => {
                return Err(FragmentResourceSourceFailure {
                    resource,
                    rejection: FragmentResourceSourceRejection::VmTerminal,
                });
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                return Err(FragmentResourceSourceFailure {
                    resource,
                    rejection: FragmentResourceSourceRejection::GenerationExhausted,
                });
            }
        };
        Ok(FragmentResourceSourceGroup {
            owner: resource,
            owner_generation,
            domain: Arc::downgrade(&self.0),
        })
    }

    #[cfg(test)]
    pub(super) fn begin_magic_source(
        &self,
        identity: Ref,
        payload: MagicPayload,
    ) -> Result<FragmentMagicSourceGroup, FragmentMagicSourceFailure> {
        let owner = ContainedFragmentMagicOwner::new(identity, payload);
        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentMagicSourceFailure {
                owner,
                rejection: FragmentMagicSourceRejection::DomainClosed,
            });
        }
        if owner
            .get()
            .identity
            .internal_domain()
            .is_some_and(|vm| !vm.same_vm(&self.0.vm))
        {
            return Err(FragmentMagicSourceFailure {
                owner,
                rejection: FragmentMagicSourceRejection::ForeignInternal,
            });
        }
        let owner_generation = match self.0.vm.mint_fragment_external_owner_generation() {
            Ok(generation) => generation,
            Err(FragmentGenerationMintError::Terminal) => {
                return Err(FragmentMagicSourceFailure {
                    owner,
                    rejection: FragmentMagicSourceRejection::VmTerminal,
                });
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                return Err(FragmentMagicSourceFailure {
                    owner,
                    rejection: FragmentMagicSourceRejection::GenerationExhausted,
                });
            }
        };
        Ok(FragmentMagicSourceGroup {
            owner,
            owner_generation,
            domain: Arc::downgrade(&self.0),
        })
    }

    #[cfg(test)]
    fn begin_external_identity_source(
        &self,
        owner: FragmentExternalIdentityOwner,
    ) -> Result<FragmentExternalIdentitySourceGroup, FragmentExternalIdentitySourceFailure> {
        let admission_open = self
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !*admission_open {
            return Err(FragmentExternalIdentitySourceFailure {
                owner,
                rejection: FragmentExternalIdentitySourceRejection::DomainClosed,
            });
        }
        let external = match &owner {
            FragmentExternalIdentityOwner::Ref(identity) => identity.internal_domain().is_none(),
            FragmentExternalIdentityOwner::Port(identity) => identity.internal_domain().is_none(),
            FragmentExternalIdentityOwner::Pid(identity) => identity.internal_domain().is_none(),
        };
        if !external {
            return Err(FragmentExternalIdentitySourceFailure {
                owner,
                rejection: FragmentExternalIdentitySourceRejection::InternalIdentity,
            });
        }
        let owner_generation = match self.0.vm.mint_fragment_external_owner_generation() {
            Ok(generation) => generation,
            Err(FragmentGenerationMintError::Terminal) => {
                return Err(FragmentExternalIdentitySourceFailure {
                    owner,
                    rejection: FragmentExternalIdentitySourceRejection::VmTerminal,
                });
            }
            Err(FragmentGenerationMintError::Exhausted) => {
                return Err(FragmentExternalIdentitySourceFailure {
                    owner,
                    rejection: FragmentExternalIdentitySourceRejection::GenerationExhausted,
                });
            }
        };
        Ok(FragmentExternalIdentitySourceGroup {
            owner,
            owner_generation,
            domain: Arc::downgrade(&self.0),
        })
    }

    #[cfg(test)]
    pub(super) fn begin_external_ref_source(
        &self,
        identity: Ref,
    ) -> Result<FragmentExternalIdentitySourceGroup, FragmentExternalIdentitySourceFailure> {
        self.begin_external_identity_source(FragmentExternalIdentityOwner::Ref(identity))
    }

    #[cfg(test)]
    pub(super) fn begin_external_port_source(
        &self,
        identity: Port,
    ) -> Result<FragmentExternalIdentitySourceGroup, FragmentExternalIdentitySourceFailure> {
        self.begin_external_identity_source(FragmentExternalIdentityOwner::Port(identity))
    }

    #[cfg(test)]
    pub(super) fn begin_external_pid_source(
        &self,
        identity: Pid,
    ) -> Result<FragmentExternalIdentitySourceGroup, FragmentExternalIdentitySourceFailure> {
        self.begin_external_identity_source(FragmentExternalIdentityOwner::Pid(identity))
    }

    #[cfg(test)]
    pub(super) fn begin_manifest(&self) -> Result<FragmentManifestBuilder, FragmentBuildRejection> {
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
            .begin_manifest_with_limit::<FragmentLeaseCarrier>(MAX_EXECUTION_EXTERNAL_OWNER_SLOT)
            .map(|inner| FragmentManifestBuilder {
                inner,
                domain: self.clone(),
            })
            .map_err(FragmentBuildRejection::ManifestDomain)
    }

    /// Consume a structural proof and exact manifest into real Building state.
    ///
    /// Private proof-only builders may populate Binary, Resource, MagicRef,
    /// and ordinary External identity owner entries. This join proves their
    /// complete locus-to-entry bijection and exact bound manifest domain before
    /// registering storage. The structural attempt report remains with the
    /// caller and never enters this lifecycle.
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
        let mut preparation = self.start_local(proof, manifest);
        loop {
            if let Some(building) = preparation.advance(usize::MAX).result? {
                return Ok(building);
            }
        }
    }

    pub(super) fn start_local(
        &self,
        proof: ValidatedFragmentStorageProof,
        manifest: LocalFragmentManifest,
    ) -> FragmentLocalPreparationSession {
        self.local_preparation(Some(proof.start_fragment_backing()), None, manifest)
    }

    pub(super) fn start_local_from_parts(
        &self,
        parts: super::structural_fragment::FragmentProofParts,
        manifest: LocalFragmentManifest,
    ) -> FragmentLocalPreparationSession {
        self.local_preparation(None, Some(parts), manifest)
    }

    fn local_preparation(
        &self,
        backing: Option<super::structural_fragment::FragmentBackingPreparationSession>,
        parts: Option<super::structural_fragment::FragmentProofParts>,
        manifest: LocalFragmentManifest,
    ) -> FragmentLocalPreparationSession {
        FragmentLocalPreparationSession {
            domain: self.clone(),
            backing,
            parts,
            manifest: Some(manifest),
            storage: None,
            roots: None,
            validation: None,
            accounting: FragmentLocalAccounting::default(),
            phase: FragmentLocalPreparationPhase::Domain,
        }
    }

    #[cfg(any(test, feature = "test-observability"))]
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
            retirements: counters.retirements.load(Ordering::Relaxed),
            live_registrations: counters.live_registrations.load(Ordering::Relaxed),
            live_backing_requested_bytes: counters
                .live_backing_requested_bytes
                .load(Ordering::Relaxed),
            live_backing_requested_allocations: counters
                .live_backing_requested_allocations
                .load(Ordering::Relaxed),
            live_manifest_requested_bytes: counters
                .live_manifest_requested_bytes
                .load(Ordering::Relaxed),
            live_manifest_requested_allocations: counters
                .live_manifest_requested_allocations
                .load(Ordering::Relaxed),
            live_manifest_retained_binary_bytes: counters
                .live_manifest_retained_binary_bytes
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

/// One VM's ordered Fragment and external-manifest shutdown authority.
///
/// Construction joins both admission domains to the same VM identity before
/// either can enter a runtime environment. Shutdown always closes new
/// Fragment admission first, then external-manifest admission. Existing
/// Fragment carriers retain their ordinary contained retirement after close.
#[must_use = "dropping the protocol owner closes Fragment and manifest admission"]
pub(super) struct FragmentProtocolVmOwner {
    fragment: Option<FragmentVmOwner>,
    manifest: Option<ExternalManifestVmOwner>,
}

impl FragmentProtocolVmOwner {
    /// Create the joined VM-local Fragment protocol domains.
    ///
    /// # Errors
    ///
    /// Returns the exact manifest or Fragment-domain construction rejection
    /// before either owner is published into a runtime environment.
    pub(super) fn new(
        vm: VmIdentityDomain,
    ) -> Result<(Self, FragmentVmDomain), FragmentBuildRejection> {
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone())
            .map_err(FragmentBuildRejection::ManifestDomain)?;
        let (fragment_owner, fragment_domain) = FragmentVmOwner::new(vm, manifest_domain)?;
        Ok((
            Self {
                fragment: Some(fragment_owner),
                manifest: Some(manifest_owner),
            },
            fragment_domain,
        ))
    }

    /// Close new Fragment admission before external-manifest admission.
    pub(super) fn begin_close(&mut self) {
        if let Some(owner) = self.fragment.take() {
            owner.close();
        }
        if let Some(owner) = self.manifest.take() {
            owner.close();
        }
    }
}

impl Drop for FragmentProtocolVmOwner {
    fn drop(&mut self) {
        self.begin_close();
    }
}

impl fmt::Debug for FragmentProtocolVmOwner {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("FragmentProtocolVmOwner(..)")
    }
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
            admission_open_atomic: std::sync::atomic::AtomicBool::new(true),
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
        let mut open = self
            .domain
            .0
            .admission_open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *open = false;
        self.domain
            .0
            .admission_open_atomic
            .store(false, Ordering::Release);
        drop(open);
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
    backing_requested_allocations: u64,
    manifest_requested_bytes: u64,
    manifest_requested_allocations: u64,
    manifest_retained_binary_bytes: u64,
}

impl FragmentRegistration {
    fn retire(&mut self) {
        let counters = &self.domain.0.counters;
        subtract(
            &counters.live_backing_requested_bytes,
            self.backing_requested_bytes,
            "Fragment backing accounting",
        );
        subtract(
            &counters.live_backing_requested_allocations,
            self.backing_requested_allocations,
            "Fragment backing allocation accounting",
        );
        subtract(
            &counters.live_manifest_requested_bytes,
            self.manifest_requested_bytes,
            "Fragment manifest byte accounting",
        );
        subtract(
            &counters.live_manifest_requested_allocations,
            self.manifest_requested_allocations,
            "Fragment manifest allocation accounting",
        );
        subtract(
            &counters.live_manifest_retained_binary_bytes,
            self.manifest_retained_binary_bytes,
            "Fragment manifest binary charge accounting",
        );
        subtract(&counters.live_registrations, 1, "Fragment registration");
        #[cfg(any(test, feature = "test-observability"))]
        increment(&counters.retirements, "Fragment retirement");
    }
}

pub(super) struct SealedFragmentBacking {
    fragment_storage: FragmentBackingV1,
    root_group: RootGroup,
    manifest: Option<LocalFragmentManifest>,
    module_literal_map_lineage: Option<ModuleLiteralMapLineageOwner>,
    detached_module_literal_origins: FragmentBox<DetachedModuleLiteralOrigin>,
    activated_module_literal_origin: Option<ImmutableLiteralSourceOrigin>,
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
    #[cfg(any(test, feature = "test-observability"))]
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

    pub(super) fn retained_requested_bytes(&self) -> u64 {
        self.registration
            .backing_requested_bytes
            .checked_add(self.registration.manifest_requested_bytes)
            .expect("registered Fragment total byte accounting was preflighted")
    }

    pub(super) fn retained_requested_allocations(&self) -> u64 {
        self.registration
            .backing_requested_allocations
            .checked_add(self.registration.manifest_requested_allocations)
            .expect("registered Fragment total allocation accounting was preflighted")
    }

    pub(super) const fn fragment_storage(&self) -> &FragmentBackingV1 {
        &self.fragment_storage
    }

    pub(super) fn module_literal_map_lineage(&self) -> Option<&ModuleLiteralMapLineage> {
        self.module_literal_map_lineage
            .as_ref()
            .map(|lineage| &lineage[0])
    }

    pub(super) fn joined_binary_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        let projection = self
            .fragment_storage
            .binary_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        let (kind, bit_len, bit_start, carrier_root, lease_id) = match projection {
            FragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            } => {
                return Ok(JoinedFragmentBinaryProjection::Inline {
                    kind,
                    bit_len,
                    data,
                });
            }
            FragmentBinaryProjection::Leased {
                kind,
                bit_len,
                bit_start,
                lease_id,
                ..
            } => (kind, bit_len, bit_start, resolved, lease_id),
            FragmentBinaryProjection::Alias {
                kind,
                bit_len,
                bit_start,
                carrier,
            } => {
                let carrier = self
                    .fragment_storage
                    .resolve_reference(carrier)
                    .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
                let FragmentBinaryProjection::Leased { lease_id, .. } = self
                    .fragment_storage
                    .binary_projection(carrier)
                    .map_err(|_| FragmentBuildRejection::ManifestLocus)?
                else {
                    return Err(FragmentBuildRejection::ManifestLocus);
                };
                (kind, bit_len, bit_start, carrier, lease_id)
            }
        };
        let id = ManifestLeaseId::from_raw_for_fragment_join(lease_id);
        let lease_carrier = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .map(|lease| lease.carrier())
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        Ok(JoinedFragmentBinaryProjection::Leased {
            kind,
            bit_len,
            bit_start,
            carrier: carrier_root,
            owner: lease_carrier
                .owner
                .binary_owner()
                .ok_or(FragmentBuildRejection::ManifestMetadata)?,
        })
    }

    pub(super) fn joined_binary_semantic_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        Ok(match self.joined_binary_projection(resolved)? {
            JoinedFragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            } => JoinedFragmentBinarySemanticView {
                kind,
                bit_len,
                storage: JoinedFragmentBinarySemanticStorage::Inline(data),
            },
            JoinedFragmentBinaryProjection::Leased {
                kind,
                bit_len,
                bit_start,
                carrier: _,
                owner,
            } => JoinedFragmentBinarySemanticView {
                kind,
                bit_len,
                storage: JoinedFragmentBinarySemanticStorage::Leased { bit_start, owner },
            },
        })
    }

    fn external_identity_owner(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&FragmentExternalIdentityOwner>, FragmentBuildRejection> {
        let Some(projection) = self
            .fragment_storage
            .external_identity_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?
        else {
            return Ok(None);
        };
        let id = ManifestLeaseId::from_raw_for_fragment_join(projection.lease_id);
        let lease = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        let carrier = lease.carrier();
        if lease.metadata().kind() != ExternalLeaseKind::ExternalIdentity
            || carrier.segment.get() != resolved.segment()
            || carrier.lease_word_offset != projection.lease_word_offset
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        let owner = carrier
            .owner
            .external_identity_owner()
            .filter(|owner| owner.kind() == projection.kind)
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        Ok(Some(owner))
    }

    fn joined_persistent_map_owner(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&ContainedFragmentLeaseOwner>, FragmentBuildRejection> {
        let Some(projection) = self
            .fragment_storage
            .persistent_map_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?
        else {
            return Ok(None);
        };
        let id = ManifestLeaseId::from_raw_for_fragment_join(projection.lease_id);
        let lease = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        let carrier = lease.carrier();
        if lease.metadata().kind() != ExternalLeaseKind::PersistentMap
            || carrier.segment.get() != resolved.segment()
            || carrier.lease_word_offset != projection.lease_word_offset
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        carrier
            .owner
            .persistent_map_owner()
            .filter(|owner| owner.belongs_to_vm(self.vm()))
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        Ok(Some(&carrier.owner))
    }

    fn persistent_map_owner(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&Arc<PersistentMapStore>>, FragmentBuildRejection> {
        Ok(self
            .joined_persistent_map_owner(resolved)?
            .and_then(ContainedFragmentLeaseOwner::persistent_map_owner))
    }

    pub(super) fn joined_external_identity_semantic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        Ok(self
            .external_identity_owner(resolved)?
            .map(|owner| JoinedFragmentExternalIdentitySemantic::new(owner, self.vm())))
    }

    fn clone_external_identity_for_b5(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<B5ExternalIdentityHandoff>, FragmentBuildRejection> {
        Ok(self
            .external_identity_owner(resolved)?
            .map(|owner| match owner.clone_exact() {
                FragmentExternalIdentityOwner::Ref(identity) => {
                    B5ExternalIdentityHandoff::Ref(identity)
                }
                FragmentExternalIdentityOwner::Port(identity) => {
                    B5ExternalIdentityHandoff::Port(identity)
                }
                FragmentExternalIdentityOwner::Pid(identity) => {
                    B5ExternalIdentityHandoff::Pid(identity)
                }
            }))
    }

    fn clone_persistent_map_for_b5(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, FragmentBuildRejection> {
        Ok(self.persistent_map_owner(resolved)?.cloned())
    }

    pub(super) fn retained_binary_lease_observation(
        &self,
    ) -> Result<FragmentBinaryLeaseObservation, FragmentBuildRejection> {
        let manifest = self
            .manifest
            .as_ref()
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        manifest.inner.leases().try_fold(
            FragmentBinaryLeaseObservation::default(),
            |mut observation, lease| {
                let Some(owner) = lease.carrier().owner.binary_owner() else {
                    return Ok(observation);
                };
                owner
                    .validate()
                    .map_err(|_| FragmentBuildRejection::ManifestMetadata)?;
                let words = owner.retained_byte_charge() / core::mem::size_of::<u64>();
                observation.retained_words = observation
                    .retained_words
                    .checked_add(words)
                    .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                observation.lease_count = observation
                    .lease_count
                    .checked_add(1)
                    .ok_or(FragmentBuildRejection::AccountingOverflow)?;
                Ok(observation)
            },
        )
    }

    pub(super) fn joined_resource_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceProjection<'_>, FragmentBuildRejection> {
        let projection = self
            .fragment_storage
            .resource_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        let id = ManifestLeaseId::from_raw_for_fragment_join(projection.lease_id);
        let carrier = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .map(|lease| lease.carrier())
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        Ok(JoinedFragmentResourceProjection {
            owner: carrier
                .owner
                .resource_owner()
                .ok_or(FragmentBuildRejection::ManifestMetadata)?,
        })
    }

    fn joined_magic_owner(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<&FragmentMagicOwner, FragmentBuildRejection> {
        let projection = self
            .fragment_storage
            .magic_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        let id = ManifestLeaseId::from_raw_for_fragment_join(projection.lease_id);
        let carrier = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .map(|lease| lease.carrier())
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        carrier
            .owner
            .magic_owner()
            .ok_or(FragmentBuildRejection::ManifestMetadata)
    }

    pub(super) fn joined_magic_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentMagicProjection<'_>, FragmentBuildRejection> {
        let owner = self.joined_magic_owner(resolved)?;
        Ok(JoinedFragmentMagicProjection {
            identity: &owner.identity,
            payload: &owner.payload,
        })
    }

    fn joined_local_magic_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection> {
        let owner = self
            .joined_magic_owner(resolved)
            .map_err(JoinedFragmentLocalMagicIdentityRejection::Manifest)?;
        let payload =
            ValidatedLocalIdentityPayload::from_same_vm_reference(&owner.identity, self.vm())
                .map_err(|rejection| match rejection {
                    LocalReferenceProjectionRejection::ExternalIdentityProvenance => {
                        JoinedFragmentLocalMagicIdentityRejection::ExternalIdentityProvenance
                    }
                    LocalReferenceProjectionRejection::ForeignVm => {
                        JoinedFragmentLocalMagicIdentityRejection::ForeignVm
                    }
                })?;
        Ok(JoinedFragmentLocalMagicIdentity { payload })
    }
}

impl Drop for SealedFragmentBacking {
    fn drop(&mut self) {
        self.registration.retire();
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
    pub(super) fn module_literal_identity(&self) -> UniqueFragmentIdentity {
        self.backing.identity()
    }

    pub(super) fn module_literal_root_count(&self) -> usize {
        self.backing.root_group.roots.count().get() as usize
    }

    pub(super) fn module_literal_resolve_root(
        &self,
        index: usize,
    ) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        let root = self
            .backing
            .root_id(index)
            .ok_or(RootResolutionRejection::UnknownRoot)?;
        self.backing.resolve_root(&root)
    }

    pub(super) const fn module_literal_storage(&self) -> &FragmentBackingV1 {
        self.backing.fragment_storage()
    }

    pub(super) fn module_literal_joined_binary_semantic_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        self.backing.joined_binary_semantic_view(resolved)
    }

    pub(super) fn module_literal_joined_external_identity_semantic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        self.backing.joined_external_identity_semantic(resolved)
    }

    pub(super) fn retain_module_literal_map_lineage(
        mut self,
        lineage: ModuleLiteralMapLineageOwner,
    ) -> Result<Self, FragmentBuildRejection> {
        let declared_root_count = self.module_literal_root_count();
        if self.backing.module_literal_map_lineage.is_some()
            || !lineage[0].belongs_to(self.backing.identity(), declared_root_count)
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        let requested_bytes = lineage[0].retained_requested_bytes();
        let requested_allocations = lineage[0].retained_requested_allocations();
        let Some(total_requested_bytes) = self
            .backing
            .registration
            .backing_requested_bytes
            .checked_add(requested_bytes)
        else {
            return Err(FragmentBuildRejection::AccountingOverflow);
        };
        let total_requested_allocations = self
            .backing
            .registration
            .backing_requested_allocations
            .checked_add(requested_allocations)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let counters = &self.backing.registration.domain.0.counters;
        if !try_add(
            &counters.live_backing_requested_allocations,
            requested_allocations,
        ) {
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(&counters.live_backing_requested_bytes, requested_bytes) {
            subtract(
                &counters.live_backing_requested_allocations,
                requested_allocations,
                "module literal map lineage allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        self.backing.registration.backing_requested_bytes = total_requested_bytes;
        self.backing.registration.backing_requested_allocations = total_requested_allocations;
        self.backing.module_literal_map_lineage = Some(lineage);
        Ok(self)
    }

    /// Consume Building state into immutable unique authority.
    ///
    /// # Errors
    ///
    /// Consumes and retires Building state if its VM terminalized before the
    /// publication linearization point.
    pub fn seal(self) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        match self.seal_recoverable() {
            Ok(fragment) => Ok(fragment),
            Err((building, rejection)) => {
                building.retire();
                Err(rejection)
            }
        }
    }

    /// Seal without retiring a backing when the VM closes at publication.
    #[allow(
        clippy::result_large_err,
        reason = "publication refusal must return the original thread-bound builder for outside-loan retirement"
    )]
    pub(super) fn seal_recoverable(
        self,
    ) -> Result<SealedUniqueFragment, (Self, FragmentBuildRejection)> {
        if !self.backing.vm().accepts_fragment_publication() {
            #[cfg(any(test, feature = "test-observability"))]
            increment(
                &self.backing.domain().0.counters.seal_vm_terminal_rejections,
                "terminal Fragment seal rejection",
            );
            return Err((self, FragmentBuildRejection::VmTerminal));
        }
        #[cfg(any(test, feature = "test-observability"))]
        increment(&self.backing.domain().0.counters.seals, "Fragment seal");
        let Self {
            backing,
            _thread_bound: _,
        } = self;
        Ok(SealedUniqueFragment { backing })
    }

    /// Strip the thread-bound construction marker while retaining only the
    /// registered backing for retirement after the source loan ends.
    pub(super) fn into_retirement(self) -> LocalFragmentBuildingRetirement {
        LocalFragmentBuildingRetirement {
            backing: self.backing,
        }
    }

    #[cfg(test)]
    pub(super) fn seal_region_set_detach_with_fault(
        self,
    ) -> Result<SealedUniqueFragment, FragmentBuildRejection> {
        let Self {
            backing,
            _thread_bound: _,
        } = self;
        #[cfg(any(test, feature = "test-observability"))]
        increment(
            &backing.domain().0.counters.seal_vm_terminal_rejections,
            "injected terminal Fragment seal rejection",
        );
        drop(backing);
        Err(FragmentBuildRejection::VmTerminal)
    }

    /// Explicitly retire an unpublished Building owner.
    pub fn retire(self) {
        drop(self);
    }
}

/// Inert retirement custody for a rejected unpublished Building backing.
#[doc(hidden)]
#[must_use = "retire the unpublished Fragment backing after its source loan"]
pub(super) struct LocalFragmentBuildingRetirement {
    backing: SealedFragmentBacking,
}

impl LocalFragmentBuildingRetirement {
    pub(super) fn retire(self) {
        drop(self.backing);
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

/// One unique Fragment backing paired with one checked semantic root.
///
/// The root coordinate is private and has no independent projection or copy
/// authority. Consuming heap-copy installation traverses only this root's
/// reachable graph. Dropping the value retires the complete backing once,
/// including every owner reachable only from unselected declared roots.
#[doc(hidden)]
#[must_use = "a selected unique Fragment root must install or retire"]
pub struct SelectedUniqueFragmentRoot {
    fragment: SealedUniqueFragment,
    root_id: RootId,
}

pub(super) struct SelectedUniqueFragmentRootBatch {
    fragment: SealedUniqueFragment,
    roots: [Option<ResolvedFragmentRoot>; 2],
    len: usize,
}

#[derive(Clone, Debug)]
pub(super) enum DetachedInlineTerm {
    Small(i64),
    Atom(AtomIndex),
    EmptyTuple,
    Nil,
}

#[allow(
    clippy::large_enum_variant,
    reason = "retain move-only Fragment custody without allocating during transfer or refusal"
)]
pub(super) enum DetachedTermStorage {
    Inline(DetachedInlineTerm),
    UniqueFragmentRoot(SelectedUniqueFragmentRoot),
}

/// Canonical move-only value crossing one process or scheduler boundary.
#[doc(hidden)]
#[must_use = "a detached term must install, transfer, or retire"]
pub struct DetachedTerm {
    storage: DetachedTermStorage,
}

pub(super) enum OwnedTermStorage {
    Inline(PortableImmediate),
    FragmentRoot(SharedFragmentRoot),
    PersistentTermValue(Arc<PersistentTermValueSource>),
    PersistentMap(PersistentNestedStoreEdge),
}

impl Clone for OwnedTermStorage {
    fn clone(&self) -> Self {
        match self {
            Self::Inline(value) => Self::Inline(value.clone()),
            Self::FragmentRoot(root) => Self::FragmentRoot(root.clone()),
            Self::PersistentTermValue(source) => Self::PersistentTermValue(Arc::clone(source)),
            Self::PersistentMap(edge) => Self::PersistentMap(edge.clone_for_root()),
        }
    }
}

impl OwnedTermStorage {
    pub(super) fn fragment_root(&self) -> Option<&SharedFragmentRoot> {
        match self {
            Self::Inline(_) => None,
            Self::FragmentRoot(root) => Some(root),
            Self::PersistentTermValue(source) => Some(&source.root),
            Self::PersistentMap(_) => None,
        }
    }

    fn persistent_value_source(&self) -> Option<&Arc<PersistentTermValueSource>> {
        match self {
            Self::PersistentTermValue(source) => Some(source),
            Self::Inline(_) | Self::FragmentRoot(_) | Self::PersistentMap(_) => None,
        }
    }
}

/// Process-independent immutable term authority.
///
/// Portable immediates retain semantic identity without a source VM's packed
/// word. Compound terms retain a checked root into immutable Fragment or
/// persistent Store backing. Cloning this value clones only the immediate
/// identity or backing capability; the final backing owner retires after the
/// last clone is dropped.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "an owned term retains its portable value or immutable backing root"]
pub struct OwnedTerm {
    pub(super) storage: OwnedTermStorage,
}

/// Why an owned resource root could not be projected from its exact manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OwnedTermResourceProjectionRejection {
    /// The retained Fragment root no longer resolves to its sealed locus.
    InvalidRoot,
    /// A resource-shaped root did not join a matching manifest owner.
    InvalidManifest,
}

/// One ordered, atomic owned-value cohort.
///
/// Portable values may be mixed freely. Every compound value is validated to
/// retain the same immutable Fragment backing, so a later resident install can
/// preserve aliases with one copy plan and one publication terminal.
#[doc(hidden)]
#[must_use = "an owned-term cohort must install or retire"]
pub struct OwnedTermCohort {
    terms: Box<[OwnedTerm]>,
}

/// Incremental one-backing admission for a preallocated ordered cohort.
#[doc(hidden)]
#[must_use = "finish or retire the owned-term cohort preparation"]
pub struct OwnedTermCohortPreparation {
    terms: Vec<OwnedTerm>,
    cursor: usize,
    backing: Option<SharedImmutableFragment>,
    persistent_map: Option<PersistentNestedStoreIdentity>,
}

/// Allocation-free consuming iteration over one validated owned-term cohort.
#[doc(hidden)]
pub struct OwnedTermCohortIter {
    terms: std::vec::IntoIter<OwnedTerm>,
}

pub(super) enum PreparedOwnedTermStorage {
    Inline(DetachedInlineTerm),
    SharedFragmentRoot(SharedFragmentRoot),
    PersistentTermValue(Arc<PersistentTermValueSource>),
    PersistentMap(PersistentNestedStoreEdge),
}

/// Move-only owned value prepared for one same-VM process installation.
///
/// Atom resolution has already joined the canonical atom to the destination
/// table. A shared Fragment root remains opaque and is revalidated against the
/// exact destination VM during heap-copy admission.
#[doc(hidden)]
#[must_use = "a prepared owned term must install or retire"]
pub struct PreparedOwnedTerm {
    storage: PreparedOwnedTermStorage,
}

/// Ordered values prepared for one same-VM resident commit.
///
/// The original cohort validates its single physical backing. The import batch
/// separately retains each role's copy purpose, so a copied key cannot acquire
/// a table value's immutable origin merely by sharing that backing.
#[doc(hidden)]
#[must_use = "a prepared owned-term cohort must install or retire"]
pub struct PreparedOwnedTermCohort {
    pub(super) batch: PreparedOwnedTermImportBatch,
}

/// One role in a destination-resolved multi-backing owned import.
pub(super) enum PreparedOwnedTermImportRole {
    Inline(DetachedInlineTerm),
    SharedRoot { source: usize, root: usize },
}

/// One exact shared backing and all selected roots imported from it.
/// The one source grouping law for both caller roles and discovered map fields.
/// Equal bytes never qualify; the immutable backing and persistent publication
/// binding must both be the original owners.
fn same_shared_import_binding(
    left: &SharedImmutableFragment,
    left_persistent: Option<&Arc<PersistentTermValueSource>>,
    right: &SharedImmutableFragment,
    right_persistent: Option<&Arc<PersistentTermValueSource>>,
) -> bool {
    Arc::ptr_eq(&left.backing, &right.backing)
        && match (left_persistent, right_persistent) {
            (None, None) => true,
            (Some(left), Some(right)) => Arc::ptr_eq(left, right),
            _ => false,
        }
}

pub(super) struct PreparedSharedOwnedTermImport {
    source: PreparedSharedOwnedTermImportSource,
}

enum PreparedSharedOwnedTermImportSource {
    Empty,
    Fragment {
        fragment: SharedImmutableFragment,
        roots: Box<[ResolvedFragmentRoot]>,
        persistent_value_source: Option<Arc<PersistentTermValueSource>>,
    },
    PersistentMap {
        edge: PersistentNestedStoreEdge,
        root_count: usize,
    },
}

/// Ordered owned values prepared for one atomic same-VM multi-source import.
///
/// Roles that share a Fragment backing name one source entry and therefore
/// preserve cross-role aliases through one copy plan. Distinct backings remain
/// distinct source owners and are admitted into the same destination
/// candidate. No source can be installed independently through this type.
#[doc(hidden)]
#[must_use = "a prepared owned-term import batch must install or retire"]
pub struct PreparedOwnedTermImportBatch {
    pub(super) incoming_message_copy: Option<IncomingOwnedMessageCopy>,
    roles: Box<[PreparedOwnedTermImportRole]>,
    shared: Box<[PreparedSharedOwnedTermImport]>,
}

/// The original message's copy purpose, independent of its optional on-heap fit.
#[derive(Clone, Copy)]
pub(super) struct IncomingOwnedMessageCopy {
    pub(super) allocation: Option<super::RegionSetIncomingMessageAllocation>,
    pub(super) payload: Option<(usize, usize)>,
    /// A retiring literal source must be copied at every selected locus.
    /// Equality here is the exact immutable backing identity, never payload.
    pub(super) retiring_fragment: Option<UniqueFragmentIdentity>,
}

/// Qualified immutable object origin, without callable code or tracing roots.
#[derive(Clone)]
pub(in crate::execution_word) struct ImmutableLiteralSourceOrigin {
    qualification: ImmutableLiteralSourceQualification,
    vm: VmIdentityDomain,
    fragment: UniqueFragmentIdentity,
}

#[derive(Clone)]
enum ImmutableLiteralSourceQualification {
    Module(Arc<ModuleLiteralSourceQualification>),
    PersistentValue(Arc<PersistentTermValuePublication>),
    Area(ResidentLiteralArea),
}

impl ImmutableLiteralSourceQualification {
    fn same_source(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Module(left), Self::Module(right)) => Arc::ptr_eq(left, right),
            (Self::PersistentValue(left), Self::PersistentValue(right)) => Arc::ptr_eq(left, right),
            (Self::Area(left), Self::Area(right)) => left.same_source(right),
            (Self::Area(area), Self::Module(origin)) | (Self::Module(origin), Self::Area(area)) => {
                origin
                    .resident_area()
                    .is_some_and(|original| area.same_source(&original))
            }
            (Self::Area(area), Self::PersistentValue(publication))
            | (Self::PersistentValue(publication), Self::Area(area)) => publication
                .literal_area_for_admission()
                .is_some_and(|original| area.same_source(original)),
            (Self::Module(_), Self::PersistentValue(_))
            | (Self::PersistentValue(_), Self::Module(_)) => false,
        }
    }

    fn resident_area(&self) -> Option<ResidentLiteralArea> {
        match self {
            Self::Module(origin) => origin.resident_area(),
            Self::PersistentValue(publication) => publication.literal_area_for_admission().cloned(),
            Self::Area(area) => Some(area.clone()),
        }
    }
}

impl ImmutableLiteralSourceOrigin {
    fn may_admit_literal_area(&self) -> bool {
        self.resident_area().is_some()
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn matches_persistent_source(
        &self,
        source: &Arc<PersistentTermValueSource>,
    ) -> bool {
        let qualification_matches = match &self.qualification {
            ImmutableLiteralSourceQualification::PersistentValue(original) => {
                Arc::ptr_eq(original, &source.publication)
            }
            ImmutableLiteralSourceQualification::Area(area) => source
                .publication
                .literal_area_for_admission()
                .is_some_and(|original| area.same_source(original)),
            ImmutableLiteralSourceQualification::Module(_) => false,
        };
        qualification_matches
            && self.fragment == source.root.fragment_identity()
            && self.vm.same_vm(source.root.vm())
    }

    pub(in crate::execution_word) fn persistent_value(
        source: &Arc<PersistentTermValueSource>,
        fragment: UniqueFragmentIdentity,
    ) -> Self {
        Self {
            qualification: ImmutableLiteralSourceQualification::PersistentValue(Arc::clone(
                &source.publication,
            )),
            vm: source.root.vm().clone(),
            fragment,
        }
    }

    pub(in crate::execution_word) fn same_source(&self, other: &Self) -> bool {
        self.qualification.same_source(&other.qualification)
            && self.vm.same_vm(&other.vm)
            && self.fragment == other.fragment
    }

    pub(in crate::execution_word) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }

    pub(in crate::execution_word) fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.fragment
    }

    pub(in crate::execution_word) fn resident_area(&self) -> Option<ResidentLiteralArea> {
        self.qualification.resident_area()
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn matches_literal_area(
        &self,
        area: &ResidentLiteralArea,
    ) -> bool {
        self.resident_area()
            .is_some_and(|original| original.same_source(area))
            && self.fragment == area.fragment_identity()
            && area.belongs_to_vm(&self.vm)
    }

    pub(in crate::execution_word) fn published_for_private_birth(&self) -> bool {
        match &self.qualification {
            ImmutableLiteralSourceQualification::Area(area) => area.is_live(),
            ImmutableLiteralSourceQualification::PersistentValue(publication) => {
                publication.literal_area_words().is_none() || publication.is_published()
            }
            ImmutableLiteralSourceQualification::Module(_) => true,
        }
    }

    pub(in crate::execution_word) fn from_resident_area(
        area: ResidentLiteralArea,
        source_root: ResolvedFragmentRoot,
    ) -> Option<Self> {
        if !area.contains_public_root(source_root) {
            return None;
        }
        let selected = area.select_internal_root(source_root)?;
        Some(Self {
            qualification: ImmutableLiteralSourceQualification::Area(area),
            vm: selected.vm().clone(),
            fragment: selected.fragment_identity(),
        })
    }

    #[cfg(test)]
    pub(super) fn persistent_publication(&self) -> Option<&Arc<PersistentTermValuePublication>> {
        match &self.qualification {
            ImmutableLiteralSourceQualification::PersistentValue(publication) => Some(publication),
            ImmutableLiteralSourceQualification::Module(_)
            | ImmutableLiteralSourceQualification::Area(_) => None,
        }
    }
}

/// Inert origin evidence for one object in an immutable detached Fragment.
pub(super) struct DetachedModuleLiteralOrigin {
    pub(super) detached_root: super::FragmentRootLocation,
    pub(super) origin: ImmutableLiteralSourceOrigin,
    pub(super) source_root: ResolvedFragmentRoot,
}

/// One exact activated-module backing and its selected public roots.
///
/// Root resolution and Flat/HAMT lineage qualification complete before this
/// move-only source can enter destination transit. The selected roots remain
/// private to the module-literal copy planner.
pub(super) struct PreparedSharedModuleLiteralImport {
    fragment: SharedImmutableFragment,
    roots: Box<[ResolvedFragmentRoot]>,
    hamt_states: Box<[Option<usize>]>,
    hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>,
    origin: Option<ImmutableLiteralSourceOrigin>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModuleLiteralImportPreparationRejection {
    Storage,
    InvalidRoot,
    InvalidLineage,
    MixedBacking,
}

/// Complete owned-term publication of one unique Fragment's exported roots.
///
/// The group is move-only. It owns the already allocated complete shared-root
/// batch and introduces no second root publication or partial-root owner.
#[doc(hidden)]
#[must_use = "an owned term root group retains every published Fragment root"]
pub struct OwnedTermRootGroup {
    roots: SharedFragmentRootGroup,
}

/// Cooperative publication of every owned root in one shared Fragment.
#[doc(hidden)]
#[must_use = "finish or retire the owned-root publication preparation"]
pub struct OwnedTermRootGroupPreparation {
    fragment: SharedImmutableFragment,
    roots: Vec<SharedFragmentRoot>,
    root_count: usize,
    cursor: usize,
    published: bool,
}

/// Allocation-free consuming iterator over a complete owned-term root group.
#[doc(hidden)]
pub struct OwnedTermIter {
    roots: std::vec::IntoIter<SharedFragmentRoot>,
}

impl fmt::Debug for SelectedUniqueFragmentRoot {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SelectedUniqueFragmentRoot")
            .field("identity", &self.fragment.identity())
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for DetachedTerm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.storage {
            DetachedTermStorage::Inline(value) => {
                formatter.debug_tuple("Inline").field(value).finish()
            }
            DetachedTermStorage::UniqueFragmentRoot(root) => formatter
                .debug_tuple("UniqueFragmentRoot")
                .field(root)
                .finish(),
        }
    }
}

impl fmt::Debug for OwnedTerm {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.storage {
            OwnedTermStorage::Inline(_) => formatter.write_str("OwnedTerm::Inline(..)"),
            OwnedTermStorage::FragmentRoot(root) => formatter
                .debug_tuple("OwnedTerm::FragmentRoot")
                .field(root)
                .finish(),
            OwnedTermStorage::PersistentTermValue(source) => formatter
                .debug_tuple("OwnedTerm::PersistentTermValue")
                .field(&source.root)
                .finish(),
            OwnedTermStorage::PersistentMap(_) => {
                formatter.write_str("OwnedTerm::PersistentMap(..)")
            }
        }
    }
}

impl fmt::Debug for OwnedTermCohort {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("OwnedTermCohort")
            .field("len", &self.terms.len())
            .finish_non_exhaustive()
    }
}

impl OwnedTermCohortPreparation {
    /// Admit one role against the cohort's single-backing law.
    ///
    /// # Errors
    ///
    /// Returns `MultipleFragmentBackings` when the next role belongs to a
    /// different Fragment or persistent-map owner.
    pub fn advance_one(&mut self) -> Result<bool, OwnedTermCohortRejection> {
        if self.cursor == self.terms.len() {
            return Ok(true);
        }
        let source = match &self.terms[self.cursor].storage {
            OwnedTermStorage::Inline(_) => None,
            OwnedTermStorage::FragmentRoot(root) => Some((Some(root.fragment.clone()), None)),
            OwnedTermStorage::PersistentTermValue(source) => {
                Some((Some(source.root.fragment.clone()), None))
            }
            OwnedTermStorage::PersistentMap(edge) => Some((None, Some(edge.identity()))),
        };
        match source {
            Some((Some(fragment), None)) => {
                if self.persistent_map.is_some() {
                    return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                }
                if let Some(expected) = &self.backing {
                    if !Arc::ptr_eq(&expected.backing, &fragment.backing) {
                        return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                    }
                } else {
                    self.backing = Some(fragment);
                }
            }
            Some((None, Some(identity))) => {
                if self.backing.is_some()
                    || self
                        .persistent_map
                        .is_some_and(|expected| expected != identity)
                {
                    return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                }
                self.persistent_map = Some(identity);
            }
            None => {}
            _ => return Err(OwnedTermCohortRejection::MultipleFragmentBackings),
        }
        self.cursor += 1;
        Ok(self.cursor == self.terms.len())
    }

    /// Adopt the completed vector without allocating.
    #[must_use]
    pub fn finish(self) -> Option<OwnedTermCohort> {
        (self.cursor == self.terms.len() && self.terms.capacity() == self.terms.len()).then(|| {
            OwnedTermCohort {
                terms: self.terms.into_boxed_slice(),
            }
        })
    }

    /// Number of ordered roles in the admitted cohort.
    #[must_use]
    pub fn len(&self) -> usize {
        self.terms.len()
    }

    /// Whether this preparation contains no owned roles.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// Number of roles already checked against the single-backing law.
    #[must_use]
    pub const fn validated_len(&self) -> usize {
        self.cursor
    }
}

impl OwnedTermCohort {
    /// Check only the persistent sources retained by this exact root cohort.
    ///
    /// A private process birth uses this allocation-free predicate inside its
    /// directory publication loan. The cohort remains owned outside that loan
    /// and supplies the original arguments if a retired source needs copying.
    /// A detached area origin is accepted only while its exact publisher is
    /// live; prepared imports with an acquired admission use their existing
    /// publication path. This check does not upgrade a source owner or drop a
    /// term.
    #[doc(hidden)]
    #[must_use]
    pub fn persistent_literals_are_published(&self) -> bool {
        self.terms.iter().all(|term| match &term.storage {
            OwnedTermStorage::Inline(_) => true,
            OwnedTermStorage::PersistentTermValue(source) => {
                source.publication.literal_area_words().is_none() || source.is_published()
            }
            OwnedTermStorage::PersistentMap(_) => true,
            OwnedTermStorage::FragmentRoot(root) => root
                .fragment
                .backing
                .detached_module_literal_origins
                .iter()
                .all(|entry| entry.origin.published_for_private_birth()),
        })
    }

    /// Reserve one exact cohort backing before an owner transition begins.
    ///
    /// The returned vector is empty and has exactly `len` slots. Callers use
    /// it to move every fallible retained-storage decision ahead of a source
    /// detach. [`Self::from_preallocated`] then adopts the filled storage
    /// without allocating.
    #[doc(hidden)]
    pub fn reserve_exact_storage(len: usize) -> Result<Vec<OwnedTerm>, OwnedTermCohortRejection> {
        if len == 0 {
            return Err(OwnedTermCohortRejection::Empty);
        }
        if take_owned_term_cohort_storage_fault(OwnedTermCohortStorageFault::Retained) {
            return Err(OwnedTermCohortRejection::Storage);
        }
        let mut exact = Vec::new();
        exact
            .try_reserve_exact(len)
            .map_err(|_| OwnedTermCohortRejection::Storage)?;
        if exact.capacity() != len {
            return Err(OwnedTermCohortRejection::Storage);
        }
        Ok(exact)
    }

    /// Adopt one filled exact cohort backing without allocating.
    ///
    /// This is the terminal half of [`Self::reserve_exact_storage`]. It keeps
    /// validation at the ownership boundary while allowing an upper layer to
    /// preflight every destination cohort before detaching a source graph.
    #[doc(hidden)]
    pub fn from_preallocated(terms: Vec<OwnedTerm>) -> Result<Self, OwnedTermCohortRejection> {
        let mut preparation = Self::prepare_preallocated(terms)?;
        while !preparation.advance_one()? {}
        Ok(preparation
            .finish()
            .expect("the synchronous drain admits every preallocated cohort role"))
    }

    /// Begin one-backing validation over exact, already reserved storage.
    #[doc(hidden)]
    pub fn prepare_preallocated(
        terms: Vec<OwnedTerm>,
    ) -> Result<OwnedTermCohortPreparation, OwnedTermCohortRejection> {
        if terms.is_empty() {
            return Err(OwnedTermCohortRejection::Empty);
        }
        if terms.capacity() != terms.len() {
            return Err(OwnedTermCohortRejection::Storage);
        }
        Ok(OwnedTermCohortPreparation {
            terms,
            cursor: 0,
            backing: None,
            persistent_map: None,
        })
    }

    fn validate_one_backing(terms: &[OwnedTerm]) -> Result<(), OwnedTermCohortRejection> {
        let mut backing = None;
        let mut persistent_map: Option<&PersistentNestedStoreEdge> = None;
        for term in terms {
            match &term.storage {
                OwnedTermStorage::Inline(_) => {}
                OwnedTermStorage::FragmentRoot(root) => {
                    if persistent_map.is_some() {
                        return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                    }
                    if let Some(expected) = backing {
                        if !Arc::ptr_eq(expected, &root.fragment.backing) {
                            return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                        }
                    } else {
                        backing = Some(&root.fragment.backing);
                    }
                }
                OwnedTermStorage::PersistentTermValue(source) => {
                    if persistent_map.is_some() {
                        return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                    }
                    if let Some(expected) = backing {
                        if !Arc::ptr_eq(expected, &source.root.fragment.backing) {
                            return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                        }
                    } else {
                        backing = Some(&source.root.fragment.backing);
                    }
                }
                OwnedTermStorage::PersistentMap(edge) => {
                    if backing.is_some() {
                        return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                    }
                    if let Some(expected) = persistent_map {
                        if !expected.same_store(edge) {
                            return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                        }
                    } else {
                        persistent_map = Some(edge);
                    }
                }
            }
        }
        Ok(())
    }

    /// Validate one nonempty cohort and retain it in exact boxed storage.
    ///
    /// Validation clones no owner. Exact retained storage is allocated
    /// fallibly after the one-backing law succeeds; every input owner retires
    /// normally if that allocation rejects.
    ///
    /// # Errors
    ///
    /// Returns an exact cohort rejection when the input is empty, its compound
    /// roles do not share one backing, or exact retained storage cannot be
    /// allocated.
    pub fn new(terms: Vec<OwnedTerm>) -> Result<Self, OwnedTermCohortRejection> {
        if terms.is_empty() {
            return Err(OwnedTermCohortRejection::Empty);
        }
        Self::validate_one_backing(&terms)?;
        let len = terms.len();
        let mut exact = Self::reserve_exact_storage(len)?;
        exact.extend(terms);
        debug_assert_eq!(exact.len(), len);
        Self::from_preallocated(exact)
    }

    /// Number of values installed by the atomic cohort.
    #[must_use]
    pub fn len(&self) -> usize {
        self.terms.len()
    }

    /// The constructor rejects an empty cohort.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        false
    }

    /// Consume the cohort into its exact caller-defined order.
    ///
    /// This performs no allocation. Upper layers must preserve any typed role
    /// schema while consuming the iterator rather than reconstructing ordinals.
    #[must_use]
    pub fn into_terms(self) -> OwnedTermCohortIter {
        OwnedTermCohortIter {
            terms: self.terms.into_vec().into_iter(),
        }
    }

    /// Borrow the ordered cohort roles without consuming retry custody.
    #[doc(hidden)]
    pub fn as_slice(&self) -> &[OwnedTerm] {
        &self.terms
    }

    /// Consume the cohort into its exact preallocated role storage.
    ///
    /// This performs no allocation and exists for the purpose-bound fanout
    /// boundary that clones immutable role owners into storage reserved before
    /// source detachment.
    #[doc(hidden)]
    #[must_use]
    pub fn into_exact_terms(self) -> Vec<OwnedTerm> {
        self.terms.into_vec()
    }

    fn into_boxed_terms(self) -> Box<[OwnedTerm]> {
        self.terms
    }

    /// Prepare this ordered cohort for one same-VM resident commit.
    ///
    /// Portable atoms are resolved before any heap-copy transit. The cohort's
    /// constructor already proved that every compound role shares one backing.
    ///
    /// # Errors
    ///
    /// Returns the resolver's error, an atom identity mismatch, or an invalid
    /// retained root rejection before any source enters transfer.
    pub fn prepare_same_vm_process_cohort_install<ResolveError>(
        self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermCohort, OwnedTermCohortPreparationRejection<ResolveError>> {
        let owned = self.into_boxed_terms();
        if take_owned_term_cohort_storage_fault(OwnedTermCohortStorageFault::PreparedRoles)
            || take_owned_term_cohort_storage_fault(OwnedTermCohortStorageFault::PreparedRoots)
        {
            return Err(OwnedTermCohortPreparationRejection::Storage);
        }
        let batch = OwnedTerm::prepare_same_vm_process_import_batch(owned.into_vec(), |atom| {
            resolve_atom.resolve(atom)
        })
        .map_err(|rejection| match rejection {
            OwnedTermImportBatchPreparationRejection::Empty => {
                unreachable!("an owned-term cohort is nonempty")
            }
            OwnedTermImportBatchPreparationRejection::AtomResolution(error) => {
                OwnedTermCohortPreparationRejection::AtomResolution(error)
            }
            OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch => {
                OwnedTermCohortPreparationRejection::AtomIdentityMismatch
            }
            OwnedTermImportBatchPreparationRejection::AtomIndex(error) => {
                OwnedTermCohortPreparationRejection::AtomIndex(error)
            }
            OwnedTermImportBatchPreparationRejection::InvalidSharedRoot => {
                OwnedTermCohortPreparationRejection::InvalidSharedRoot
            }
            OwnedTermImportBatchPreparationRejection::Storage => {
                OwnedTermCohortPreparationRejection::Storage
            }
        })?;
        Ok(PreparedOwnedTermCohort { batch })
    }
}

impl Iterator for OwnedTermCohortIter {
    type Item = OwnedTerm;

    fn next(&mut self) -> Option<Self::Item> {
        self.terms.next()
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.terms.size_hint()
    }
}

impl ExactSizeIterator for OwnedTermCohortIter {}

impl DoubleEndedIterator for OwnedTermCohortIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.terms.next_back()
    }
}

impl std::iter::FusedIterator for OwnedTermCohortIter {}

impl OwnedTerm {
    /// Observe whether two compound owners retain the exact same source root.
    ///
    /// This compares immutable backing and root coordinates, not BEAM value
    /// equality, and grants no access or publication authority. Portable
    /// immediates have no retained compound source root.
    #[doc(hidden)]
    #[must_use]
    pub fn has_same_retained_root(&self, other: &Self) -> bool {
        match (self.storage.fragment_root(), other.storage.fragment_root()) {
            (Some(left), Some(right)) => left.same_storage(right),
            (None, None) => match (&self.storage, &other.storage) {
                (OwnedTermStorage::PersistentMap(left), OwnedTermStorage::PersistentMap(right)) => {
                    left.same_store(right)
                }
                _ => false,
            },
            _ => false,
        }
    }

    /// Whether this owner can enter a process heap in the given VM.
    ///
    /// Portable immediates have no source VM. Compound owners retain their
    /// original VM provenance and can enter only that VM's heaps.
    #[must_use]
    pub fn can_import_into(&self, vm: &VmIdentityDomain) -> bool {
        match &self.storage {
            OwnedTermStorage::Inline(_) => true,
            OwnedTermStorage::FragmentRoot(root) => root.belongs_to_vm(vm),
            OwnedTermStorage::PersistentTermValue(source) => source.root.belongs_to_vm(vm),
            OwnedTermStorage::PersistentMap(edge) => edge.belongs_to_vm(vm),
        }
    }

    /// Publication eligibility of this exact table-value source role.
    ///
    /// Returns `None` for ordinary detached inputs and portable immediates.
    /// This observes eligibility only; it never changes resident attribution
    /// or examines nested immutable origins in an ordinary detached Fragment.
    #[doc(hidden)]
    #[must_use]
    pub fn persistent_value_is_published(&self) -> Option<bool> {
        self.storage
            .persistent_value_source()
            .map(|source| source.is_published())
    }

    /// Retain one private semantic source without moving the detached owner.
    /// A comparison retry therefore keeps the same exact Fragment or portable
    /// immediate even when its scratch allocation is refused.
    pub(super) fn clone_persistent_root_for_semantics(&self) -> PersistentRoot {
        match &self.storage {
            OwnedTermStorage::Inline(value) => PersistentRoot::inline(value.clone()),
            OwnedTermStorage::FragmentRoot(root) => {
                PersistentRoot::from_owned_semantic_fragment(root.clone())
            }
            OwnedTermStorage::PersistentTermValue(source) => {
                PersistentRoot::from_persistent_term_source(Arc::clone(source))
            }
            OwnedTermStorage::PersistentMap(edge) => {
                PersistentRoot::from_nested_store_edge(edge.clone_for_root())
            }
        }
    }

    /// Clone the exact resource handle retained by a resource-shaped root.
    ///
    /// Portable immediates and other Fragment shapes return `None`. The
    /// returned handle retains the same allocation and open or closed state;
    /// this operation neither invokes close nor exposes a resident descriptor.
    ///
    /// # Errors
    ///
    /// Rejects an invalid root or a resource shape without its matching
    /// manifest owner before cloning any resource handle.
    pub fn as_resource_ref(
        &self,
    ) -> Result<Option<ResourceRef>, OwnedTermResourceProjectionRejection> {
        let Some(root) = self.storage.fragment_root() else {
            return Ok(None);
        };
        let resolved = root
            .resolve()
            .map_err(|_| OwnedTermResourceProjectionRejection::InvalidRoot)?;
        if resolved.shape() != FragmentObjectShape::Resource {
            return Ok(None);
        }
        let projection = root
            .fragment
            .backing
            .joined_resource_projection(resolved)
            .map_err(|_| OwnedTermResourceProjectionRejection::InvalidManifest)?;
        Ok(Some(projection.owner.clone()))
    }

    /// Return a retained portable small integer without exposing its word.
    #[doc(hidden)]
    #[must_use]
    pub fn as_portable_small(&self) -> Option<i64> {
        match &self.storage {
            OwnedTermStorage::Inline(value) => value.as_small(),
            OwnedTermStorage::FragmentRoot(_)
            | OwnedTermStorage::PersistentTermValue(_)
            | OwnedTermStorage::PersistentMap(_) => None,
        }
    }

    /// Whether this owned value is the canonical empty-list immediate.
    ///
    /// This observation does not project or traverse a compound Fragment.
    #[must_use]
    pub fn is_portable_nil(&self) -> bool {
        match &self.storage {
            OwnedTermStorage::Inline(value) => value.is_nil(),
            OwnedTermStorage::FragmentRoot(_)
            | OwnedTermStorage::PersistentTermValue(_)
            | OwnedTermStorage::PersistentMap(_) => false,
        }
    }

    /// Whether this owned value is the canonical empty-tuple immediate.
    ///
    /// This observation does not project or traverse a compound Fragment.
    #[doc(hidden)]
    #[must_use]
    pub fn is_portable_empty_tuple(&self) -> bool {
        match &self.storage {
            OwnedTermStorage::Inline(value) => value.is_empty_tuple(),
            OwnedTermStorage::FragmentRoot(_)
            | OwnedTermStorage::PersistentTermValue(_)
            | OwnedTermStorage::PersistentMap(_) => false,
        }
    }

    /// Borrow the canonical identity of a portable atom.
    ///
    /// Compound values and the other portable immediate families return
    /// `None`. This exposes semantic identity only: no execution word,
    /// Fragment coordinate, backing owner, or process affinity leaves the
    /// owned value. Process signal routing uses this narrow observation to
    /// preserve the `normal` and direct `kill` sentinel cases before a reason
    /// enters a recipient heap.
    #[must_use]
    pub fn as_portable_atom(&self) -> Option<&Atom> {
        match &self.storage {
            OwnedTermStorage::Inline(value) => value.as_atom(),
            OwnedTermStorage::FragmentRoot(_)
            | OwnedTermStorage::PersistentTermValue(_)
            | OwnedTermStorage::PersistentMap(_) => None,
        }
    }

    /// Wrap one operation-scoped shared root selected from a persistent map.
    ///
    /// This private constructor exists only so the purpose-bound map-pair
    /// transaction can reuse the exact multi-backing Fragment planner. The
    /// original Store root remains retained independently.
    pub(super) fn from_persistent_map_pair_fragment(root: SharedFragmentRoot) -> Self {
        Self {
            storage: OwnedTermStorage::FragmentRoot(root),
        }
    }

    /// Prepare one ordered, independently backed value batch for a single
    /// same-VM resident transaction.
    ///
    /// Portable atoms are resolved before any Fragment source enters transfer.
    /// Compound roles are grouped by exact shared backing identity. Repeated
    /// roles over one backing retain one copy source and preserve aliases;
    /// roles over different backings remain independent sources for the one
    /// destination candidate.
    ///
    /// # Errors
    ///
    /// Returns a preparation rejection when portable atom resolution fails,
    /// retained roots are invalid, grouping counters overflow, or exact batch
    /// storage cannot be allocated.
    pub fn prepare_same_vm_process_import_batch<ResolveError>(
        terms: Vec<Self>,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermImportBatch, OwnedTermImportBatchPreparationRejection<ResolveError>>
    {
        let prepared = Self::prepare_same_vm_process_import_batch_borrowed(&terms, |atom| {
            AtomResolver::resolve(&mut resolve_atom, atom)
        })?;
        drop(terms);
        Ok(prepared)
    }

    /// Prepare borrowed sources while their original owner retains retry custody.
    ///
    /// # Errors
    /// Returns source qualification, atom resolution or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_same_vm_process_import_batch_borrowed<ResolveError>(
        terms: &[Self],
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermImportBatch, OwnedTermImportBatchPreparationRejection<ResolveError>>
    {
        enum SharedBuilder {
            Fragment {
                fragment: SharedImmutableFragment,
                roots: Vec<ResolvedFragmentRoot>,
                persistent_value_source: Option<Arc<PersistentTermValueSource>>,
            },
            PersistentMap {
                edge: PersistentNestedStoreEdge,
                root_count: usize,
            },
        }

        if terms.is_empty() {
            return Err(OwnedTermImportBatchPreparationRejection::Empty);
        }
        let role_count = terms.len();
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(role_count)
            .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
        if roles.capacity() != role_count {
            return Err(OwnedTermImportBatchPreparationRejection::Storage);
        }
        let mut shared = Vec::<SharedBuilder>::new();
        for term in terms {
            match &term.storage {
                OwnedTermStorage::Inline(value) => {
                    let inline = if let Some(small) = value.as_small() {
                        DetachedInlineTerm::Small(small)
                    } else if let Some(atom) = value.as_atom() {
                        let resolved = resolve_atom
                            .resolve(atom.clone())
                            .map_err(OwnedTermImportBatchPreparationRejection::AtomResolution)?;
                        if resolved.atom() != atom {
                            return Err(
                                OwnedTermImportBatchPreparationRejection::AtomIdentityMismatch,
                            );
                        }
                        ExecutionWord::atom(resolved.index())
                            .map_err(OwnedTermImportBatchPreparationRejection::AtomIndex)?;
                        DetachedInlineTerm::Atom(resolved)
                    } else if value.is_empty_tuple() {
                        DetachedInlineTerm::EmptyTuple
                    } else {
                        debug_assert!(value.is_nil());
                        DetachedInlineTerm::Nil
                    };
                    roles.push(PreparedOwnedTermImportRole::Inline(inline));
                }
                OwnedTermStorage::FragmentRoot(_) | OwnedTermStorage::PersistentTermValue(_) => {
                    let root = term
                        .storage
                        .fragment_root()
                        .expect("a compound role retains its root");
                    let persistent_value_source = term.storage.persistent_value_source();
                    let resolved = root
                        .resolve()
                        .map_err(|_| OwnedTermImportBatchPreparationRejection::InvalidSharedRoot)?;
                    let source = shared.iter().position(|candidate| match candidate {
                        SharedBuilder::Fragment {
                            fragment,
                            persistent_value_source: candidate_source,
                            ..
                        } => same_shared_import_binding(
                            fragment,
                            candidate_source.as_ref(),
                            &root.fragment,
                            persistent_value_source,
                        ),
                        SharedBuilder::PersistentMap { .. } => false,
                    });
                    let source = match source {
                        Some(source) => source,
                        None => {
                            shared
                                .try_reserve(1)
                                .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
                            let source = shared.len();
                            shared.push(SharedBuilder::Fragment {
                                fragment: root.fragment.clone(),
                                roots: Vec::new(),
                                persistent_value_source: persistent_value_source.map(Arc::clone),
                            });
                            source
                        }
                    };
                    let SharedBuilder::Fragment { roots, .. } = &mut shared[source] else {
                        unreachable!("Fragment source search selects only Fragment backings")
                    };
                    roots
                        .try_reserve(1)
                        .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
                    let selected = roots.len();
                    roots.push(resolved);
                    roles.push(PreparedOwnedTermImportRole::SharedRoot {
                        source,
                        root: selected,
                    });
                }
                OwnedTermStorage::PersistentMap(edge) => {
                    let source = shared.iter().position(|candidate| match candidate {
                        SharedBuilder::PersistentMap {
                            edge: candidate, ..
                        } => candidate.same_store(edge),
                        SharedBuilder::Fragment { .. } => false,
                    });
                    let source = match source {
                        Some(source) => source,
                        None => {
                            shared
                                .try_reserve(1)
                                .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
                            let source = shared.len();
                            shared.push(SharedBuilder::PersistentMap {
                                edge: edge.clone_for_root(),
                                root_count: 0,
                            });
                            source
                        }
                    };
                    let SharedBuilder::PersistentMap { root_count, .. } = &mut shared[source]
                    else {
                        unreachable!("Store source search selects only Store backings")
                    };
                    let selected = *root_count;
                    *root_count = root_count
                        .checked_add(1)
                        .ok_or(OwnedTermImportBatchPreparationRejection::Storage)?;
                    roles.push(PreparedOwnedTermImportRole::SharedRoot {
                        source,
                        root: selected,
                    });
                }
            }
        }

        let source_count = shared.len();
        let mut exact_shared = Vec::new();
        exact_shared
            .try_reserve_exact(source_count)
            .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
        if exact_shared.capacity() != source_count {
            return Err(OwnedTermImportBatchPreparationRejection::Storage);
        }
        for source in shared {
            let source = match source {
                SharedBuilder::Fragment {
                    fragment,
                    roots,
                    persistent_value_source,
                } => {
                    let root_count = roots.len();
                    let mut exact_roots = Vec::new();
                    exact_roots
                        .try_reserve_exact(root_count)
                        .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
                    if exact_roots.capacity() != root_count {
                        return Err(OwnedTermImportBatchPreparationRejection::Storage);
                    }
                    exact_roots.extend(roots);
                    PreparedSharedOwnedTermImportSource::Fragment {
                        fragment,
                        roots: exact_roots.into_boxed_slice(),
                        persistent_value_source,
                    }
                }
                SharedBuilder::PersistentMap { edge, root_count } => {
                    PreparedSharedOwnedTermImportSource::PersistentMap { edge, root_count }
                }
            };
            exact_shared.push(PreparedSharedOwnedTermImport { source });
        }
        Ok(PreparedOwnedTermImportBatch {
            incoming_message_copy: None,
            roles: roles.into_boxed_slice(),
            shared: exact_shared.into_boxed_slice(),
        })
    }

    /// Retain one canonical portable small integer.
    ///
    /// # Errors
    ///
    /// Rejects an integer outside the signed i60 immediate range.
    pub fn portable_small(value: i64) -> Result<Self, PortableImmediateRejection> {
        Ok(Self {
            storage: OwnedTermStorage::Inline(PortableImmediate::small(value)?),
        })
    }

    /// Retain one canonical atom identity without a source VM's packed index.
    pub fn portable_atom(atom: Atom) -> Self {
        Self {
            storage: OwnedTermStorage::Inline(PortableImmediate::atom(atom)),
        }
    }

    /// Retain the canonical zero-word empty tuple.
    pub fn portable_empty_tuple() -> Self {
        Self {
            storage: OwnedTermStorage::Inline(PortableImmediate::empty_tuple()),
        }
    }

    /// Retain canonical nil.
    pub fn portable_nil() -> Self {
        Self {
            storage: OwnedTermStorage::Inline(PortableImmediate::nil()),
        }
    }

    /// Resolve portable identity before one same-VM process installation.
    ///
    /// Compound values do not call `resolve_atom`. Their exact Fragment VM is
    /// checked later by the destination heap-copy admission. Atom resolution
    /// happens before root scratch or Fragment consumption and the returned
    /// canonical identity is checked before it can enter the prepared value.
    ///
    /// # Errors
    ///
    /// Returns the resolver's error, an atom identity mismatch, or an invalid
    /// retained Fragment root rejection before destination mutation.
    pub fn prepare_same_vm_process_install<ResolveError>(
        self,
        mut resolve_atom: impl AtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTerm, OwnedTermInstallPreparationRejection<ResolveError>> {
        let storage = match self.storage {
            OwnedTermStorage::Inline(value) => {
                let inline = if let Some(small) = value.as_small() {
                    DetachedInlineTerm::Small(small)
                } else if let Some(atom) = value.as_atom() {
                    let resolved = resolve_atom
                        .resolve(atom.clone())
                        .map_err(OwnedTermInstallPreparationRejection::AtomResolution)?;
                    if resolved.atom() != atom {
                        return Err(OwnedTermInstallPreparationRejection::AtomIdentityMismatch);
                    }
                    ExecutionWord::atom(resolved.index())
                        .map_err(OwnedTermInstallPreparationRejection::AtomIndex)?;
                    DetachedInlineTerm::Atom(resolved)
                } else if value.is_empty_tuple() {
                    DetachedInlineTerm::EmptyTuple
                } else {
                    debug_assert!(value.is_nil());
                    DetachedInlineTerm::Nil
                };
                PreparedOwnedTermStorage::Inline(inline)
            }
            OwnedTermStorage::FragmentRoot(root) => {
                PreparedOwnedTermStorage::SharedFragmentRoot(root)
            }
            OwnedTermStorage::PersistentTermValue(source) => {
                PreparedOwnedTermStorage::PersistentTermValue(source)
            }
            OwnedTermStorage::PersistentMap(edge) => PreparedOwnedTermStorage::PersistentMap(edge),
        };
        Ok(PreparedOwnedTerm { storage })
    }

    #[cfg(test)]
    fn shares_fragment_backing_with(&self, other: &Self) -> bool {
        match (self.storage.fragment_root(), other.storage.fragment_root()) {
            (Some(left), Some(right)) => left.shares_backing_with(right),
            _ => false,
        }
    }
}

impl PreparedOwnedTerm {
    pub(super) fn into_storage(self) -> PreparedOwnedTermStorage {
        self.storage
    }
}

impl PreparedOwnedTermImportBatch {
    /// Whether this prepared import retains an origin that can name an exact
    /// literal area. This is a storage preadmission hint only. The import
    /// still asks the area for its actual admission during copy planning.
    #[doc(hidden)]
    #[must_use]
    pub fn may_admit_literal_area_admissions(&self) -> bool {
        self.shared
            .iter()
            .any(PreparedSharedOwnedTermImport::may_admit_literal_area_admissions)
    }

    /// Select message copying and retain its original receiver-authored fit.
    /// `None` keeps message purpose for an off-heap queue. The first original
    /// role is the payload; a later live trace-label role has ordinary copy
    /// purpose, including its literal words.
    #[doc(hidden)]
    pub fn with_incoming_message_allocation(
        mut self,
        allocation: Option<super::RegionSetIncomingMessageAllocation>,
    ) -> Self {
        let payload = match self.roles.first() {
            Some(PreparedOwnedTermImportRole::SharedRoot { source, root }) => {
                Some((*source, *root))
            }
            Some(PreparedOwnedTermImportRole::Inline(_)) | None => None,
        };
        self.incoming_message_copy = Some(IncomingOwnedMessageCopy {
            allocation,
            payload,
            retiring_fragment: None,
        });
        self
    }

    pub(super) fn into_import_parts(
        self,
    ) -> (
        Box<[PreparedOwnedTermImportRole]>,
        Box<[PreparedSharedOwnedTermImport]>,
    ) {
        (self.roles, self.shared)
    }

    #[allow(
        clippy::result_large_err,
        reason = "materialization returns the exact move-only import batch on refusal without allocating"
    )]
    pub(super) fn materialize_store_sources(
        mut self,
        lease: &super::SchedulerTermLease,
    ) -> Result<
        Self,
        (
            Self,
            OwnedTermImportBatchPreparationRejection<core::convert::Infallible>,
        ),
    > {
        for index in 0..self.shared.len() {
            if let Err(rejection) = self.shared[index].materialize_persistent_map(lease) {
                return Err((self, rejection));
            }
        }
        Ok(self)
    }
}

impl PreparedSharedOwnedTermImport {
    pub(in crate::execution_word) fn may_admit_literal_area_admissions(&self) -> bool {
        let PreparedSharedOwnedTermImportSource::Fragment {
            fragment,
            persistent_value_source,
            ..
        } = &self.source
        else {
            return false;
        };
        persistent_value_source
            .as_ref()
            .is_some_and(|source| source.publication.literal_area_for_admission().is_some())
            || fragment
                .backing
                .activated_module_literal_origin
                .as_ref()
                .is_some_and(ImmutableLiteralSourceOrigin::may_admit_literal_area)
            || fragment
                .backing
                .detached_module_literal_origins
                .iter()
                .any(|entry| entry.origin.may_admit_literal_area())
    }

    pub(super) fn materialize_persistent_map(
        &mut self,
        lease: &super::SchedulerTermLease,
    ) -> Result<(), OwnedTermImportBatchPreparationRejection<core::convert::Infallible>> {
        let source =
            std::mem::replace(&mut self.source, PreparedSharedOwnedTermImportSource::Empty);
        self.source = match source {
            PreparedSharedOwnedTermImportSource::Fragment {
                fragment,
                roots,
                persistent_value_source,
            } => PreparedSharedOwnedTermImportSource::Fragment {
                fragment,
                roots,
                persistent_value_source,
            },
            PreparedSharedOwnedTermImportSource::PersistentMap { edge, root_count } => {
                match materialize_persistent_map_import(edge, root_count, lease) {
                    Ok((fragment, roots)) => PreparedSharedOwnedTermImportSource::Fragment {
                        fragment,
                        roots,
                        persistent_value_source: None,
                    },
                    Err((edge, rejection)) => {
                        self.source =
                            PreparedSharedOwnedTermImportSource::PersistentMap { edge, root_count };
                        return Err(rejection);
                    }
                }
            }
            PreparedSharedOwnedTermImportSource::Empty => {
                unreachable!("a prepared source is not observed during materialization")
            }
        };
        Ok(())
    }

    pub(super) fn qualify_persistent_value_source(
        &mut self,
        source: &Arc<PersistentTermValueSource>,
    ) -> bool {
        let PreparedSharedOwnedTermImportSource::Fragment {
            fragment,
            persistent_value_source,
            ..
        } = &mut self.source
        else {
            return false;
        };
        if persistent_value_source.is_some() || !fragment.backing.vm().same_vm(source.root.vm()) {
            return false;
        }
        *persistent_value_source = Some(Arc::clone(source));
        true
    }

    fn into_copy_source_parts(self) -> (FragmentHeapCopyBacking, FragmentHeapCopyRootSelection) {
        let PreparedSharedOwnedTermImportSource::Fragment {
            fragment,
            roots,
            persistent_value_source,
        } = self.source
        else {
            unreachable!("persistent Store sources materialize before copy planning")
        };
        let roots = match persistent_value_source {
            Some(source) => FragmentHeapCopyRootSelection::PersistentValueCohort {
                roots,
                origin: ImmutableLiteralSourceOrigin::persistent_value(
                    &source,
                    fragment.identity(),
                ),
                source,
            },
            None => FragmentHeapCopyRootSelection::OwnedCohort(roots),
        };
        (FragmentHeapCopyBacking::Shared(fragment), roots)
    }

    pub(super) fn into_nonmoving_copy_source(self) -> FragmentHeapCopySource {
        let (backing, roots) = self.into_copy_source_parts();
        FragmentHeapCopySource {
            persistent_borrows: OnceLock::new(),
            backing: Some(backing),
            roots,
        }
    }

    pub(super) fn retire_contained(self) -> bool {
        let Self { source } = self;
        match source {
            fragment @ PreparedSharedOwnedTermImportSource::Fragment { .. } => {
                Self { source: fragment }
                    .into_nonmoving_copy_source()
                    .retire_contained()
            }
            PreparedSharedOwnedTermImportSource::PersistentMap { edge, .. } => {
                drop(edge);
                false
            }
            PreparedSharedOwnedTermImportSource::Empty => {
                unreachable!("an import source is not retired while moving")
            }
        }
    }

    pub(super) fn root_count(&self) -> usize {
        match &self.source {
            PreparedSharedOwnedTermImportSource::Fragment { roots, .. } => roots.len(),
            PreparedSharedOwnedTermImportSource::PersistentMap { root_count, .. } => *root_count,
            PreparedSharedOwnedTermImportSource::Empty => {
                unreachable!("an import source is not observed while moving")
            }
        }
    }

    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        let (backing, roots) = self.into_copy_source_parts();
        FragmentHeapCopyTerminal {
            backing: Some(backing),
            roots,
        }
        .reject_clock(rejection)
    }

    pub(super) fn into_import_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        let (backing, roots) = self.into_copy_source_parts();
        FragmentHeapCopyTransit {
            backing: Some(backing),
            destination,
            roots,
        }
    }
}

// Keep the exact Store edge paired with its materialization cause on failure.
#[allow(clippy::type_complexity)]
fn materialize_persistent_map_import(
    edge: PersistentNestedStoreEdge,
    root_count: usize,
    lease: &super::SchedulerTermLease,
) -> Result<
    (SharedImmutableFragment, Box<[ResolvedFragmentRoot]>),
    (
        PersistentNestedStoreEdge,
        OwnedTermImportBatchPreparationRejection<core::convert::Infallible>,
    ),
> {
    if root_count == 0 {
        return Err((
            edge,
            OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
        ));
    }
    let mut roots = Vec::new();
    roots.try_reserve_exact(root_count).map_err(|_| {
        (
            edge.clone_for_root(),
            OwnedTermImportBatchPreparationRejection::Storage,
        )
    })?;
    if roots.capacity() != root_count {
        return Err((edge, OwnedTermImportBatchPreparationRejection::Storage));
    }
    let (fragment, _) = match super::region_set::seal_nested_store_owned_fragment(lease, &edge) {
        Ok(fragment) => fragment,
        Err(rejection) => {
            let rejection = match rejection {
                super::RegionSetFragmentDetachRejection::AllocationFailure => {
                    OwnedTermImportBatchPreparationRejection::Storage
                }
                _ => OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
            };
            return Err((edge, rejection));
        }
    };
    let detached = match fragment.into_detached_root(0) {
        Ok(root) => root,
        Err(_) => {
            return Err((
                edge,
                OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
            ));
        }
    };
    let owned = match detached.into_owned() {
        Ok(owned) => owned,
        Err(_) => {
            return Err((
                edge,
                OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
            ));
        }
    };
    let OwnedTermStorage::FragmentRoot(root) = owned.storage else {
        return Err((
            edge,
            OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
        ));
    };
    let resolved = match root.resolve() {
        Ok(resolved) => resolved,
        Err(_) => {
            return Err((
                edge,
                OwnedTermImportBatchPreparationRejection::InvalidSharedRoot,
            ));
        }
    };
    for _ in 0..root_count {
        roots.push(resolved);
    }
    Ok((root.fragment.clone(), roots.into_boxed_slice()))
}

type SelectedModuleLiteralRoot = (
    SharedFragmentRoot,
    Option<usize>,
    Option<Arc<ActivatedModuleLiteralHamtCohort>>,
);

/// Borrow the same public-root and lineage qualification used by import.
pub(in crate::execution_word) fn qualify_borrowed_module_literal_root(
    selected: &SharedFragmentRoot,
    expected_hamt_state: Option<usize>,
    hamts: Option<&Arc<ActivatedModuleLiteralHamtCohort>>,
) -> Result<ResolvedFragmentRoot, ModuleLiteralImportPreparationRejection> {
    let resolved = selected
        .resolve()
        .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
    let fragment = &selected.fragment;
    let declared = usize::try_from(fragment.backing.root_group.roots.count().get())
        .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
    let index = usize::try_from(
        selected
            .root
            .declared_ordinal()
            .ok_or(ModuleLiteralImportPreparationRejection::InvalidRoot)?
            .get()
            - 1,
    )
    .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
    if index >= declared {
        return Err(ModuleLiteralImportPreparationRejection::InvalidRoot);
    }
    match fragment.backing.module_literal_map_lineage() {
        Some(lineage) => {
            if !lineage.belongs_to(fragment.identity(), declared)
                || index >= lineage.public_root_count()
            {
                return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
            }
            match (expected_hamt_state, lineage.representation(resolved)) {
                (
                    Some(expected),
                    Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }),
                ) if expected == state_index => {}
                (None, Some(ModuleLiteralMapRepresentation::Flat { .. }) | None) => {}
                _ => return Err(ModuleLiteralImportPreparationRejection::InvalidLineage),
            }
        }
        None if expected_hamt_state.is_none() => {}
        None => return Err(ModuleLiteralImportPreparationRejection::InvalidLineage),
    }
    if let Some(cohort) = hamts {
        let lineage = fragment
            .backing
            .module_literal_map_lineage()
            .ok_or(ModuleLiteralImportPreparationRejection::InvalidLineage)?;
        if !cohort.matches_source(
            fragment.identity(),
            declared,
            lineage.large_postorder().len(),
        ) || expected_hamt_state.is_some_and(|index| cohort.store(index).is_none())
        {
            return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
        }
    } else if expected_hamt_state.is_some() {
        return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
    }
    Ok(resolved)
}

impl PreparedSharedModuleLiteralImport {
    pub(in crate::execution_word) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.fragment.backing.vm().same_vm(vm)
    }

    pub(in crate::execution_word) fn may_admit_literal_area_admissions(&self) -> bool {
        self.origin
            .as_ref()
            .is_some_and(ImmutableLiteralSourceOrigin::may_admit_literal_area)
            || self
                .fragment
                .backing
                .activated_module_literal_origin
                .as_ref()
                .is_some_and(ImmutableLiteralSourceOrigin::may_admit_literal_area)
            || self
                .fragment
                .backing
                .detached_module_literal_origins
                .iter()
                .any(|entry| entry.origin.may_admit_literal_area())
    }

    pub(in crate::execution_word) fn prepare_activation(
        selected: Box<[(SharedFragmentRoot, Option<usize>)]>,
    ) -> Result<Self, ModuleLiteralImportPreparationRejection> {
        if selected.is_empty() {
            return Err(ModuleLiteralImportPreparationRejection::InvalidRoot);
        }
        let selected_count = selected.len();
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(selected_count)
            .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
        let mut hamt_states = Vec::new();
        hamt_states
            .try_reserve_exact(selected_count)
            .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
        if roots.capacity() != selected_count || hamt_states.capacity() != selected_count {
            return Err(ModuleLiteralImportPreparationRejection::Storage);
        }

        let mut retained_fragment: Option<SharedImmutableFragment> = None;
        for (selected_root, expected_hamt_state) in selected.into_vec() {
            let resolved = selected_root
                .resolve()
                .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            let SharedFragmentRoot { fragment, root } = selected_root;
            if let Some(expected_fragment) = &retained_fragment
                && !Arc::ptr_eq(&expected_fragment.backing, &fragment.backing)
            {
                return Err(ModuleLiteralImportPreparationRejection::MixedBacking);
            }
            let declared_root_count =
                usize::try_from(fragment.backing.root_group.roots.count().get())
                    .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            let root_index = usize::try_from(
                root.declared_ordinal()
                    .ok_or(ModuleLiteralImportPreparationRejection::InvalidRoot)?
                    .get()
                    - 1,
            )
            .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            let lineage = fragment
                .backing
                .module_literal_map_lineage()
                .ok_or(ModuleLiteralImportPreparationRejection::InvalidLineage)?;
            if !lineage.belongs_to(fragment.identity(), declared_root_count)
                || root_index >= lineage.public_root_count()
            {
                return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
            }
            match (expected_hamt_state, lineage.representation(resolved)) {
                (
                    Some(expected),
                    Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }),
                ) if expected == state_index => {}
                (None, Some(ModuleLiteralMapRepresentation::Flat { .. }) | None) => {}
                _ => return Err(ModuleLiteralImportPreparationRejection::InvalidLineage),
            }
            roots.push(resolved);
            hamt_states.push(expected_hamt_state);
            if retained_fragment.is_none() {
                retained_fragment = Some(fragment);
            }
        }
        Ok(Self {
            fragment: retained_fragment.expect("a nonempty selection retains one backing"),
            roots: roots.into_boxed_slice(),
            hamt_states: hamt_states.into_boxed_slice(),
            hamts: None,
            origin: None,
        })
    }

    pub(in crate::execution_word) fn into_activation_heap_copy_source(
        self,
    ) -> FragmentHeapCopySource {
        FragmentHeapCopySource {
            persistent_borrows: OnceLock::new(),
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            roots: FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots: self.roots,
                hamt_states: self.hamt_states,
                hamts: None,
                origin: self.origin,
            },
        }
    }

    pub(super) fn prepare(
        selected: Box<[SelectedModuleLiteralRoot]>,
        qualification: Arc<ModuleLiteralSourceQualification>,
        vm: VmIdentityDomain,
    ) -> Result<Self, ModuleLiteralImportPreparationRejection> {
        if selected.is_empty() {
            return Err(ModuleLiteralImportPreparationRejection::InvalidRoot);
        }
        let selected_count = selected.len();
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(selected_count)
            .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
        if roots.capacity() != selected_count {
            return Err(ModuleLiteralImportPreparationRejection::Storage);
        }
        let mut hamt_states = Vec::new();
        hamt_states
            .try_reserve_exact(selected_count)
            .map_err(|_| ModuleLiteralImportPreparationRejection::Storage)?;
        if hamt_states.capacity() != selected_count {
            return Err(ModuleLiteralImportPreparationRejection::Storage);
        }

        let mut retained_fragment: Option<SharedImmutableFragment> = None;
        let mut retained_hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>> = None;
        for (selected_root, expected_hamt_state, hamts) in selected.into_vec() {
            let resolved = selected_root
                .resolve()
                .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            let SharedFragmentRoot { fragment, root } = selected_root;
            if let Some(expected_fragment) = &retained_fragment
                && !Arc::ptr_eq(&expected_fragment.backing, &fragment.backing)
            {
                return Err(ModuleLiteralImportPreparationRejection::MixedBacking);
            }

            let declared_root_count =
                usize::try_from(fragment.backing.root_group.roots.count().get())
                    .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            let root_index = usize::try_from(
                root.declared_ordinal()
                    .ok_or(ModuleLiteralImportPreparationRejection::InvalidRoot)?
                    .get()
                    - 1,
            )
            .map_err(|_| ModuleLiteralImportPreparationRejection::InvalidRoot)?;
            if root_index >= declared_root_count {
                return Err(ModuleLiteralImportPreparationRejection::InvalidRoot);
            }
            match fragment.backing.module_literal_map_lineage() {
                Some(lineage) => {
                    if !lineage.belongs_to(fragment.identity(), declared_root_count)
                        || root_index >= lineage.public_root_count()
                    {
                        return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
                    }
                    match (expected_hamt_state, lineage.representation(resolved)) {
                        (
                            Some(expected),
                            Some(ModuleLiteralMapRepresentation::Hamt { state_index, .. }),
                        ) if expected == state_index => {}
                        (None, Some(ModuleLiteralMapRepresentation::Flat { .. }) | None) => {}
                        _ => {
                            return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
                        }
                    }
                }
                None if expected_hamt_state.is_none() => {}
                None => return Err(ModuleLiteralImportPreparationRejection::InvalidLineage),
            }

            if let Some(cohort) = hamts {
                let lineage = fragment
                    .backing
                    .module_literal_map_lineage()
                    .ok_or(ModuleLiteralImportPreparationRejection::InvalidLineage)?;
                if !cohort.matches_source(
                    fragment.identity(),
                    declared_root_count,
                    lineage.large_postorder().len(),
                ) || expected_hamt_state
                    .is_some_and(|state_index| cohort.store(state_index).is_none())
                {
                    return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
                }
                match &retained_hamts {
                    Some(expected) if !Arc::ptr_eq(expected, &cohort) => {
                        return Err(ModuleLiteralImportPreparationRejection::InvalidLineage);
                    }
                    Some(_) => {}
                    None => retained_hamts = Some(cohort),
                }
            }

            roots.push(resolved);
            hamt_states.push(expected_hamt_state);
            if retained_fragment.is_none() {
                retained_fragment = Some(fragment);
            }
        }

        let fragment = retained_fragment.expect("a nonempty selection retains one backing");
        let origin = ImmutableLiteralSourceOrigin {
            qualification: ImmutableLiteralSourceQualification::Module(qualification),
            vm,
            fragment: fragment.identity(),
        };
        Ok(Self {
            fragment,
            roots: roots.into_boxed_slice(),
            hamt_states: hamt_states.into_boxed_slice(),
            hamts: retained_hamts,
            origin: Some(origin),
        })
    }

    pub(super) fn into_nonmoving_copy_source(self) -> FragmentHeapCopySource {
        FragmentHeapCopySource {
            persistent_borrows: OnceLock::new(),
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            roots: FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots: self.roots,
                hamt_states: self.hamt_states,
                hamts: self.hamts,
                origin: self.origin,
            },
        }
    }

    pub(super) fn from_nonmoving_copy_source(mut source: FragmentHeapCopySource) -> Self {
        let Some(FragmentHeapCopyBacking::Shared(fragment)) = source.backing.take() else {
            unreachable!("a reversible module batch retains its original shared backing")
        };
        let FragmentHeapCopyRootSelection::ModuleLiteralCohort {
            roots,
            hamt_states,
            hamts,
            origin,
        } = core::mem::replace(&mut source.roots, FragmentHeapCopyRootSelection::All)
        else {
            unreachable!("a reversible module batch retains its selected literal roots")
        };
        Self {
            fragment,
            roots,
            hamt_states,
            hamts,
            origin,
        }
    }

    pub(super) fn retire_contained(self) -> bool {
        FragmentHeapCopySource {
            persistent_borrows: OnceLock::new(),
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            roots: FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots: self.roots,
                hamt_states: self.hamt_states,
                hamts: self.hamts,
                origin: self.origin,
            },
        }
        .retire_contained()
    }

    pub(super) fn root_count(&self) -> usize {
        debug_assert_eq!(self.roots.len(), self.hamt_states.len());
        self.roots.len()
    }

    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        let mut terminal =
            FragmentHeapCopyTerminal::from_owner(FragmentHeapCopyBacking::Shared(self.fragment));
        terminal.roots = FragmentHeapCopyRootSelection::ModuleLiteralCohort {
            roots: self.roots,
            hamt_states: self.hamt_states,
            hamts: self.hamts,
            origin: self.origin,
        };
        terminal.reject_clock(rejection)
    }

    pub(super) fn into_import_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        FragmentHeapCopyTransit {
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            destination,
            roots: FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots: self.roots,
                hamt_states: self.hamt_states,
                hamts: self.hamts,
                origin: self.origin,
            },
        }
    }
}

impl OwnedTermRootGroup {
    /// Number of owned roots in the complete cohort.
    #[must_use]
    pub fn len(&self) -> usize {
        self.roots.len()
    }

    /// The structural Fragment contract makes this group nonempty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.roots.is_empty()
    }

    /// Consume the complete group without allocating another root container.
    #[must_use]
    pub fn into_terms(self) -> OwnedTermIter {
        OwnedTermIter {
            roots: self.roots.into_roots().into_iter(),
        }
    }
}

impl OwnedTermRootGroupPreparation {
    /// Publish one root capability, returning whether the batch is complete.
    ///
    /// The exact vector capacity and shared Fragment authority were admitted
    /// when the preparation was created. This step performs no allocation.
    ///
    /// # Errors
    ///
    /// Returns a root-publication rejection if the next declared root cannot
    /// be resolved or its accounting cannot be recorded.
    pub fn advance_one(&mut self) -> Result<bool, SharedRootPublicationRejection> {
        if self.cursor < self.root_count {
            let index = self.cursor;
            let root = self
                .fragment
                .backing
                .root_id(index)
                .ok_or(SharedRootPublicationRejection::InvalidRoot)?;
            self.fragment
                .backing
                .resolve_root(&root)
                .map_err(|_| SharedRootPublicationRejection::InvalidRoot)?;
            self.roots.push(SharedFragmentRoot {
                fragment: self.fragment.clone(),
                root,
            });
            self.cursor += 1;
            #[cfg(any(test, feature = "test-observability"))]
            if inject_shared_root_publication_fault(self.roots.len()) {
                return Err(SharedRootPublicationRejection::FaultInjected);
            }
        }
        if self.cursor != self.root_count {
            return Ok(false);
        }
        if self.published {
            return Ok(true);
        }
        #[cfg(any(test, feature = "test-observability"))]
        {
            let root_count = u64::try_from(self.root_count)
                .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?;
            let counters = &self.fragment.backing.domain().0.counters;
            if !try_add(&counters.shared_root_capabilities, root_count) {
                return Err(SharedRootPublicationRejection::AccountingOverflow);
            }
            if !try_add(&counters.shared_root_publications, 1) {
                subtract(
                    &counters.shared_root_capabilities,
                    root_count,
                    "shared Fragment root-capability accounting rollback",
                );
                return Err(SharedRootPublicationRejection::AccountingOverflow);
            }
        }
        self.published = true;
        Ok(true)
    }

    /// Adopt the completed capability vector as an owned root group.
    #[must_use]
    pub fn finish(self) -> Option<OwnedTermRootGroup> {
        if !self.published || self.cursor != self.root_count || self.roots.len() != self.root_count
        {
            return None;
        }
        Some(OwnedTermRootGroup {
            roots: SharedFragmentRootGroup { roots: self.roots },
        })
    }

    /// Number of exported root capabilities admitted by this preparation.
    #[must_use]
    pub const fn root_count(&self) -> usize {
        self.root_count
    }

    /// Number of root capabilities already resolved and seated.
    #[must_use]
    pub const fn prepared_root_count(&self) -> usize {
        self.cursor
    }
}

impl Iterator for OwnedTermIter {
    type Item = OwnedTerm;

    fn next(&mut self) -> Option<Self::Item> {
        self.roots.next().map(|root| OwnedTerm {
            storage: OwnedTermStorage::FragmentRoot(root),
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        self.roots.size_hint()
    }
}

impl DoubleEndedIterator for OwnedTermIter {
    fn next_back(&mut self) -> Option<Self::Item> {
        self.roots.next_back().map(|root| OwnedTerm {
            storage: OwnedTermStorage::FragmentRoot(root),
        })
    }
}

impl ExactSizeIterator for OwnedTermIter {}

impl DetachedTerm {
    pub(super) fn from_inline(value: DetachedInlineTerm) -> Self {
        Self {
            storage: DetachedTermStorage::Inline(value),
        }
    }

    pub(super) fn into_storage(self) -> DetachedTermStorage {
        self.storage
    }

    /// Promote this move-only value into immutable shared ownership.
    ///
    /// A selected unique Fragment publishes its complete exported-root cohort
    /// through the existing shared authority, retains the exact checked root,
    /// and drops every sibling capability. No root coordinate is reconstructed
    /// or exposed.
    ///
    /// # Errors
    ///
    /// Returns a publication rejection when sharing the unique Fragment or
    /// resolving and retaining its selected root fails.
    ///
    /// # Panics
    ///
    /// Panics only if an internally created detached small no longer satisfies
    /// the canonical signed i60 invariant.
    pub fn into_owned(self) -> Result<OwnedTerm, OwnedTermPublicationRejection> {
        match self.storage {
            DetachedTermStorage::Inline(DetachedInlineTerm::Small(value)) => {
                Ok(OwnedTerm::portable_small(value)
                    .expect("a detached small already satisfies the canonical i60 bound"))
            }
            DetachedTermStorage::Inline(DetachedInlineTerm::Atom(atom)) => {
                Ok(OwnedTerm::portable_atom(atom.atom().clone()))
            }
            DetachedTermStorage::Inline(DetachedInlineTerm::EmptyTuple) => {
                Ok(OwnedTerm::portable_empty_tuple())
            }
            DetachedTermStorage::Inline(DetachedInlineTerm::Nil) => Ok(OwnedTerm::portable_nil()),
            DetachedTermStorage::UniqueFragmentRoot(root) => root.into_owned(),
        }
    }
}

impl SelectedUniqueFragmentRoot {
    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        self.fragment.reject_heap_copy_destination(rejection)
    }

    pub(super) fn into_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransferFailure> {
        let Self { fragment, root_id } = self;
        let root = fragment
            .backing
            .resolve_root(&root_id)
            .expect("a selected root remains valid in its immutable unique backing");
        let mut transit = fragment.into_heap_copy_transit(destination)?;
        transit.roots = FragmentHeapCopyRootSelection::One(root);
        Ok(transit)
    }

    fn into_owned(self) -> Result<OwnedTerm, OwnedTermPublicationRejection> {
        let Self { fragment, root_id } = self;
        let shared = fragment
            .into_shared()
            .map_err(OwnedTermPublicationRejection::Share)?;
        let roots = shared
            .publish_roots()
            .map_err(OwnedTermPublicationRejection::Roots)?;
        drop(shared);
        let root =
            roots
                .into_matching_root(&root_id)
                .ok_or(OwnedTermPublicationRejection::Roots(
                    SharedRootPublicationRejection::InvalidRoot,
                ))?;
        Ok(OwnedTerm {
            storage: OwnedTermStorage::FragmentRoot(root),
        })
    }
}

impl SelectedUniqueFragmentRootBatch {
    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        self.fragment.reject_heap_copy_destination(rejection)
    }

    pub(super) fn into_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> Result<FragmentHeapCopyTransit, FragmentHeapCopyTransferFailure> {
        let Self {
            fragment,
            roots,
            len,
        } = self;
        let mut transit = fragment.into_heap_copy_transit(destination)?;
        transit.roots = FragmentHeapCopyRootSelection::Batch { roots, len };
        Ok(transit)
    }
}

struct DetachedOriginsValidation {
    entries: Option<FragmentBox<DetachedModuleLiteralOrigin>>,
    next: usize,
    previous: Option<u64>,
    checked_owner: bool,
    complete: bool,
}

pub(super) struct FragmentDetachedOriginsPreparationSession {
    storage: FragmentDetachedOriginsPreparationStorage,
    _thread_bound: PhantomData<Rc<()>>,
}

/// Inert unique custody of the original registered backing and unpublished
/// origin evidence. Only a seated session can validate or install it.
pub(super) struct FragmentDetachedOriginsPreparationStorage {
    backing: Option<SealedFragmentBacking>,
    validation: DetachedOriginsValidation,
}

pub(super) struct FragmentDetachedOriginsPreparationStep {
    pub(super) work_performed: usize,
    pub(super) result: Result<FragmentDetachedOriginsPreparationProgress, FragmentBuildRejection>,
}

pub(super) enum FragmentDetachedOriginsPreparationProgress {
    Pending,
    Ready,
}

impl FragmentDetachedOriginsPreparationSession {
    pub(super) fn into_storage(self) -> FragmentDetachedOriginsPreparationStorage {
        self.storage
    }

    pub(super) fn from_storage(storage: FragmentDetachedOriginsPreparationStorage) -> Self {
        Self {
            storage,
            _thread_bound: PhantomData,
        }
    }

    pub(super) fn advance(&mut self, budget: usize) -> FragmentDetachedOriginsPreparationStep {
        let mut work_performed = 0;
        while work_performed < budget {
            work_performed += 1;
            match self.storage.validation.advance_one(
                self.storage
                    .backing
                    .as_mut()
                    .expect("origin installation retains unique backing"),
            ) {
                Ok(false) => {}
                Ok(true) => {
                    return FragmentDetachedOriginsPreparationStep {
                        work_performed,
                        result: Ok(FragmentDetachedOriginsPreparationProgress::Ready),
                    };
                }
                Err(error) => {
                    return FragmentDetachedOriginsPreparationStep {
                        work_performed,
                        result: Err(error),
                    };
                }
            }
        }
        FragmentDetachedOriginsPreparationStep {
            work_performed,
            result: Ok(FragmentDetachedOriginsPreparationProgress::Pending),
        }
    }

    pub(super) fn take_ready(&mut self) -> SealedUniqueFragment {
        assert!(
            self.storage.validation.complete,
            "origin evidence is installed"
        );
        SealedUniqueFragment {
            backing: self
                .storage
                .backing
                .take()
                .expect("completed origin installation retains unique backing"),
        }
    }
}

impl DetachedOriginsValidation {
    fn new(entries: FragmentBox<DetachedModuleLiteralOrigin>) -> Self {
        Self {
            entries: Some(entries),
            next: 0,
            previous: None,
            checked_owner: false,
            complete: false,
        }
    }

    fn advance_one(
        &mut self,
        backing: &mut SealedFragmentBacking,
    ) -> Result<bool, FragmentBuildRejection> {
        if self.complete {
            return Ok(true);
        }
        let entries = self
            .entries
            .as_ref()
            .expect("unpublished origins are retained");
        if !self.checked_owner {
            if !backing.detached_module_literal_origins.is_empty()
                || backing.activated_module_literal_origin.is_some()
            {
                return Err(FragmentBuildRejection::ManifestMetadata);
            }
            self.checked_owner = true;
            return Ok(false);
        }
        if let Some(entry) = entries.get(self.next) {
            if !entry.origin.belongs_to_vm(backing.vm()) {
                return Err(FragmentBuildRejection::ManifestMetadata);
            }
            backing
                .fragment_storage
                .resolve_location(entry.detached_root)
                .ok_or(FragmentBuildRejection::ManifestLocus)?;
            // The detach writer emits one origin per destination object in
            // increasing destination order. Verify that contract directly;
            // sorting would conceal an unbounded normalization tail.
            let selector = entry.detached_root.same_backing_selector();
            if self.previous.is_some_and(|previous| previous >= selector) {
                return Err(FragmentBuildRejection::ManifestMetadata);
            }
            self.previous = Some(selector);
            self.next += 1;
            return Ok(false);
        }
        let requested_bytes = entries
            .len()
            .checked_mul(core::mem::size_of::<DetachedModuleLiteralOrigin>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let requested_allocations = u64::from(!entries.is_empty());
        backing
            .manifest
            .as_ref()
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        let total_bytes = backing
            .registration
            .backing_requested_bytes
            .checked_add(requested_bytes)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        total_bytes
            .checked_add(backing.registration.manifest_requested_bytes)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let total_allocations = backing
            .registration
            .backing_requested_allocations
            .checked_add(requested_allocations)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        total_allocations
            .checked_add(backing.registration.manifest_requested_allocations)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let counters = &backing.registration.domain.0.counters;
        if !try_add(
            &counters.live_backing_requested_allocations,
            requested_allocations,
        ) {
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(&counters.live_backing_requested_bytes, requested_bytes) {
            subtract(
                &counters.live_backing_requested_allocations,
                requested_allocations,
                "detached literal origin allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        backing.registration.backing_requested_bytes = total_bytes;
        backing.registration.backing_requested_allocations = total_allocations;
        backing.detached_module_literal_origins = self
            .entries
            .take()
            .expect("qualified origin storage is retained");
        self.complete = true;
        Ok(true)
    }
}

impl SealedUniqueFragment {
    /// Qualify the original immutable literal backing before any Store retains it.
    pub(in crate::execution_word) fn stamp_activated_module_literal_origin(
        mut self,
        qualification: Arc<ModuleLiteralSourceQualification>,
        vm: VmIdentityDomain,
    ) -> Result<Self, FragmentBuildRejection> {
        if !self.backing.vm().same_vm(&vm)
            || self.backing.activated_module_literal_origin.is_some()
            || !self.backing.detached_module_literal_origins.is_empty()
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        self.backing.activated_module_literal_origin = Some(ImmutableLiteralSourceOrigin {
            qualification: ImmutableLiteralSourceQualification::Module(qualification),
            vm,
            fragment: self.backing.identity(),
        });
        Ok(self)
    }

    /// Attach preallocated, destination-ordered origin evidence before exposure.
    /// The synchronous entry drains the same per-origin validator as detach.
    pub(super) fn install_detached_module_literal_origins(
        &mut self,
        entries: impl Into<FragmentBox<DetachedModuleLiteralOrigin>>,
    ) -> Result<(), FragmentBuildRejection> {
        let mut validation = DetachedOriginsValidation::new(entries.into());
        while !validation.advance_one(&mut self.backing)? {}
        Ok(())
    }

    pub(super) fn start_detached_module_literal_origins(
        self,
        entries: impl Into<FragmentBox<DetachedModuleLiteralOrigin>>,
    ) -> FragmentDetachedOriginsPreparationSession {
        FragmentDetachedOriginsPreparationSession {
            storage: FragmentDetachedOriginsPreparationStorage {
                backing: Some(self.backing),
                validation: DetachedOriginsValidation::new(entries.into()),
            },
            _thread_bound: PhantomData,
        }
    }

    pub(super) fn into_detached_root(
        self,
        index: usize,
    ) -> Result<DetachedTerm, RootResolutionRejection> {
        let root_id = self
            .backing
            .root_id(index)
            .ok_or(RootResolutionRejection::UnknownRoot)?;
        self.backing.resolve_root(&root_id)?;
        Ok(DetachedTerm {
            storage: DetachedTermStorage::UniqueFragmentRoot(SelectedUniqueFragmentRoot {
                fragment: self,
                root_id,
            }),
        })
    }

    /// Consume unique authority into one complete owned-root publication.
    ///
    /// Sharing and root-vector admission complete before root resolution starts.
    /// The same preparation used by bounded callers is drained here.
    ///
    /// # Errors
    ///
    /// Returns a publication rejection when the unique backing cannot be
    /// shared or its complete exported-root cohort cannot be retained.
    ///
    /// # Panics
    ///
    /// Panics only if the synchronous drain cannot finish a fully advanced
    /// root publication.
    pub fn into_owned_roots(self) -> Result<OwnedTermRootGroup, OwnedTermPublicationRejection> {
        let mut preparation = self.prepare_owned_roots()?;
        while !preparation
            .advance_one()
            .map_err(OwnedTermPublicationRejection::Roots)?
        {}
        Ok(preparation
            .finish()
            .expect("the synchronous drain publishes every exported root"))
    }

    /// Admit the exact root-vector capacity, then share the sealed backing.
    ///
    /// Root resolution and capability creation then advance one exported root
    /// at a time. Allocation latency is confined to this admission call; each
    /// advance uses the pre-admitted vector and performs no allocation.
    #[doc(hidden)]
    pub fn prepare_owned_roots(
        self,
    ) -> Result<OwnedTermRootGroupPreparation, OwnedTermPublicationRejection> {
        self.prepare_owned_roots_recoverable()
            .map_err(|(fragment, error)| {
                drop(fragment);
                error
            })
    }

    /// Admit root storage before irreversible sharing, preserving the original
    /// unique owner on any refusal for retirement outside the resident loan.
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains the actual unique owner without a new allocation"
    )]
    pub(super) fn prepare_owned_roots_recoverable(
        self,
    ) -> Result<OwnedTermRootGroupPreparation, (Self, OwnedTermPublicationRejection)> {
        if let Err(error) = self.validate_share() {
            return Err((self, OwnedTermPublicationRejection::Share(error)));
        }
        if self.backing.module_literal_map_lineage.is_some() {
            return Err((
                self,
                OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::InvalidRoot),
            ));
        }
        let root_count = match usize::try_from(self.backing.root_group.roots.count().get()) {
            Ok(count) => count,
            _ => {
                return Err((
                    self,
                    OwnedTermPublicationRejection::Roots(
                        SharedRootPublicationRejection::AccountingOverflow,
                    ),
                ));
            }
        };
        if root_count == 0 {
            return Err((
                self,
                OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::InvalidRoot),
            ));
        }
        let mut roots = Vec::new();
        #[cfg(test)]
        let refused = OWNED_ROOT_PREPARATION_ALLOCATION_FAULT.with(|armed| armed.replace(false));
        #[cfg(not(test))]
        let refused = false;
        if refused || roots.try_reserve_exact(root_count).is_err() {
            return Err((
                self,
                OwnedTermPublicationRejection::Roots(SharedRootPublicationRejection::Storage),
            ));
        }
        #[cfg(test)]
        {
            let runtime = OWNED_ROOT_PREPARATION_TERMINALIZE_AFTER_RESERVE
                .with(|owner| owner.borrow_mut().take());
            drop(runtime);
        }
        let fragment = match self.into_shared_recoverable() {
            Ok(fragment) => fragment,
            Err((fragment, error)) => {
                return Err((fragment, OwnedTermPublicationRejection::Share(error)));
            }
        };
        Ok(OwnedTermRootGroupPreparation {
            fragment,
            roots,
            root_count,
            cursor: 0,
            published: false,
        })
    }

    pub(super) fn into_message_root_batch(
        self,
        payload: Option<usize>,
        live_label: Option<usize>,
    ) -> Result<SelectedUniqueFragmentRootBatch, RootResolutionRejection> {
        let mut roots = [None; 2];
        let mut len = 0_usize;
        for index in [payload, live_label].into_iter().flatten() {
            let root_id = self
                .backing
                .root_id(index)
                .ok_or(RootResolutionRejection::UnknownRoot)?;
            roots[len] = Some(self.backing.resolve_root(&root_id)?);
            len += 1;
        }
        if len == 0 {
            return Err(RootResolutionRejection::UnknownRoot);
        }
        Ok(SelectedUniqueFragmentRootBatch {
            fragment: self,
            roots,
            len,
        })
    }

    pub(super) fn region_set_detach_retained_manifest_accounting(&self) -> (u64, u64, u64) {
        let registration = &self.backing.registration;
        (
            registration.manifest_requested_bytes,
            registration.manifest_requested_allocations,
            registration.manifest_retained_binary_bytes,
        )
    }

    pub(super) fn region_set_detach_retained_backing_accounting(&self) -> (u64, u64) {
        let registration = &self.backing.registration;
        (
            registration.backing_requested_bytes,
            registration.backing_requested_allocations,
        )
    }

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
            backing: Some(FragmentHeapCopyBacking::Unique(backing)),
            destination,
            roots: FragmentHeapCopyRootSelection::All,
        };
        let backing = transit
            .backing
            .as_ref()
            .map(FragmentHeapCopyBacking::backing)
            .expect("a fresh heap-copy transit owns one backing");
        let transfer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            #[cfg(test)]
            FRAGMENT_HEAP_COPY_TRANSFER_PANIC.with(|armed| {
                if armed.replace(false) {
                    panic!("injected Fragment heap-copy transfer panic");
                }
            });
            if !transit.destination.belongs_to_vm(backing.vm()) {
                #[cfg(any(test, feature = "test-observability"))]
                increment(
                    &backing.domain().0.counters.transfer_vm_rejections,
                    "Fragment heap-copy transfer rejection",
                );
                return Err(UniqueFragmentTransferRejection::DestinationVmMismatch);
            }
            if !backing.vm().accepts_fragment_publication() {
                #[cfg(any(test, feature = "test-observability"))]
                increment(
                    &backing.domain().0.counters.transfer_vm_terminal_rejections,
                    "terminal Fragment transfer rejection",
                );
                return Err(UniqueFragmentTransferRejection::DestinationVmTerminal);
            }
            #[cfg(any(test, feature = "test-observability"))]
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
        self.into_shared_recoverable().map_err(|(fragment, error)| {
            drop(fragment);
            error
        })
    }

    fn validate_share(&self) -> Result<(), FragmentShareRejection> {
        if !self.backing.vm().accepts_fragment_publication() {
            #[cfg(any(test, feature = "test-observability"))]
            increment(
                &self
                    .backing
                    .domain()
                    .0
                    .counters
                    .share_vm_terminal_rejections,
                "terminal Fragment share rejection",
            );
            return Err(FragmentShareRejection::VmTerminal);
        }
        Ok(())
    }

    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged owner for contained retirement without allocation"
    )]
    fn into_shared_recoverable(
        self,
    ) -> Result<SharedImmutableFragment, (Self, FragmentShareRejection)> {
        if let Err(error) = self.validate_share() {
            return Err((self, error));
        }
        #[cfg(any(test, feature = "test-observability"))]
        increment(
            &self.backing.domain().0.counters.shares,
            "Fragment shared publication",
        );
        let Self { backing } = self;
        Ok(SharedImmutableFragment {
            backing: Arc::new(backing),
        })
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
    /// A backing with a module-literal public/private root partition rejects
    /// this general operation. Its private purpose seam publishes only the
    /// checked public prefix and leaves internal identities unexposed.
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
        if self.backing.module_literal_map_lineage.is_some() {
            return Err(SharedRootPublicationRejection::InvalidRoot);
        }
        let root_count = usize::try_from(self.backing.root_group.roots.count().get())
            .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?;
        self.publish_root_prefix(root_count)
    }

    /// Publish only the public image-root prefix retained by one activated
    /// module-literal backing.
    ///
    /// Internal roots remain unmaterialized opaque identities in the backing.
    /// They can be minted only by the lineage-qualified heap-copy operation.
    pub(super) fn publish_module_literal_public_roots(
        &self,
    ) -> Result<SharedFragmentRootGroup, SharedRootPublicationRejection> {
        let lineage = self
            .backing
            .module_literal_map_lineage()
            .ok_or(SharedRootPublicationRejection::InvalidRoot)?;
        if !lineage.belongs_to(
            self.backing.identity(),
            usize::try_from(self.backing.root_group.roots.count().get())
                .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?,
        ) {
            return Err(SharedRootPublicationRejection::InvalidRoot);
        }
        self.publish_root_prefix(lineage.public_root_count())
    }

    fn publish_root_prefix(
        &self,
        root_count: usize,
    ) -> Result<SharedFragmentRootGroup, SharedRootPublicationRejection> {
        let declared_root_count = usize::try_from(self.backing.root_group.roots.count().get())
            .map_err(|_| SharedRootPublicationRejection::AccountingOverflow)?;
        if root_count == 0 || root_count > declared_root_count {
            return Err(SharedRootPublicationRejection::InvalidRoot);
        }
        #[cfg(any(test, feature = "test-observability"))]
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
            #[cfg(any(test, feature = "test-observability"))]
            if inject_shared_root_publication_fault(roots.len()) {
                return Err(SharedRootPublicationRejection::FaultInjected);
            }
        }

        #[cfg(any(test, feature = "test-observability"))]
        {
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

/// One exact shared Fragment owner paired with one opaque declared root.
///
/// The `RootId` alone retains neither domain nor backing. This capability's
/// shared owner supplies the exact backing and generation needed for private
/// resolution. Public batches contain exported roots. The module-literal copy
/// planner can also mint a lineage-qualified internal root without exposing
/// its identity. Clone and drop perform only ordinary shared-owner retain and
/// release; they never inspect a term word or invoke family dispatch.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "a shared Fragment root retains its exact owner and root identity"]
pub struct SharedFragmentRoot {
    fragment: SharedImmutableFragment,
    root: RootId,
}

impl SharedFragmentRoot {
    /// Borrow the complete original root table for literal-area preparation.
    /// Discovery roots retain backing closure without becoming process roots.
    pub(super) fn literal_area_roots(
        &self,
    ) -> impl ExactSizeIterator<Item = Result<ResolvedFragmentRoot, RootResolutionRejection>> + '_
    {
        let backing = &self.fragment.backing;
        backing
            .root_group
            .roots
            .literal_area_locations()
            .iter()
            .map(|location| {
                backing
                    .fragment_storage
                    .resolve_location(*location)
                    .ok_or(RootResolutionRejection::InvalidTarget)
            })
    }

    /// Test actual inherited literal provenance for a copy occurrence.
    /// Retirement changes borrowing eligibility, not the retained shell's origin.
    pub(super) fn is_literal_copy_root(&self, resolved: ResolvedFragmentRoot) -> bool {
        let mut index = 0;
        loop {
            if let Some(is_literal) = self.literal_copy_root_step(resolved, index) {
                return is_literal;
            }
            index += 1;
        }
    }

    /// Qualify one actual literal origin without admitting its Area.
    pub(super) fn literal_copy_origin_step_borrowed(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<Option<(&ImmutableLiteralSourceOrigin, ResolvedFragmentRoot)>> {
        if let Some(origin) = &self.fragment.backing.activated_module_literal_origin {
            return Some(Some((origin, resolved)));
        }
        let Some(origin) = self
            .fragment
            .backing
            .detached_module_literal_origins
            .get(index)
        else {
            return Some(None);
        };
        if origin.detached_root == resolved.root_location() {
            Some(Some((&origin.origin, origin.source_root)))
        } else {
            None
        }
    }

    pub(super) fn literal_copy_origin_step(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<Option<(ImmutableLiteralSourceOrigin, ResolvedFragmentRoot)>> {
        self.literal_copy_origin_step_borrowed(resolved, index)
            .map(|selected| selected.map(|(origin, root)| (origin.clone(), root)))
    }

    /// Check one retained literal origin while preparing a bounded copy.
    ///
    /// `None` means the caller must advance to the next origin entry. An
    /// activated origin qualifies every root without scanning detached origins.
    pub(super) fn literal_copy_root_step(
        &self,
        resolved: ResolvedFragmentRoot,
        index: usize,
    ) -> Option<bool> {
        if self
            .fragment
            .backing
            .activated_module_literal_origin
            .is_some()
        {
            return Some(true);
        }

        let Some(origin) = self
            .fragment
            .backing
            .detached_module_literal_origins
            .get(index)
        else {
            return Some(false);
        };
        if origin.detached_root == resolved.root_location() {
            Some(true)
        } else {
            None
        }
    }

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

    pub(in crate::execution_word) fn fragment_identity_for_literal_reuse(
        &self,
    ) -> UniqueFragmentIdentity {
        self.fragment.identity()
    }

    pub(super) fn resolve(&self) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        self.fragment.backing.resolve_root(&self.root)
    }

    pub(super) fn select_internal_root(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Self, RootResolutionRejection> {
        let location = resolved.root_location();
        if self
            .fragment
            .backing
            .fragment_storage
            .resolve_location(location)
            != Some(resolved)
        {
            return Err(RootResolutionRejection::InvalidTarget);
        }
        let mut root = self.root.clone();
        root.selector = location.same_backing_selector();
        Ok(Self {
            fragment: self.fragment.clone(),
            root,
        })
    }

    pub(super) fn module_literal_map_lineage(&self) -> Option<&ModuleLiteralMapLineage> {
        self.fragment.backing.module_literal_map_lineage()
    }

    pub(super) fn reject_heap_copy_destination(
        self,
        _rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        FragmentHeapCopyClockFailure {
            retirement_panicked: retire_shared_fragment_root(self),
            accounting_panicked: false,
        }
    }

    pub(super) fn into_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        let root = self
            .resolve()
            .expect("an owned term retains one checked root in immutable backing");
        let Self { fragment, root: _ } = self;
        FragmentHeapCopyTransit {
            backing: Some(FragmentHeapCopyBacking::Shared(fragment)),
            destination,
            roots: FragmentHeapCopyRootSelection::One(root),
        }
    }

    pub(super) fn projection(
        &self,
    ) -> Result<(&FragmentBackingV1, ResolvedFragmentRoot), RootResolutionRejection> {
        let resolved = self.resolve()?;
        Ok((&self.fragment.backing.fragment_storage, resolved))
    }

    #[cfg(test)]
    pub(super) fn numeric_projection(
        &self,
    ) -> Result<
        super::structural_fragment::FragmentNumericProjection<'_>,
        super::structural_fragment::FragmentProjectionRejection,
    > {
        let resolved = self.resolve().map_err(|_| {
            super::structural_fragment::FragmentProjectionRejection::MalformedObject
        })?;
        self.fragment
            .backing
            .fragment_storage
            .numeric_projection(resolved)
    }

    /// Project exact pointer identity for one joined legacy resource locus.
    pub(super) fn joined_resource_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, FragmentBuildRejection> {
        self.fragment
            .backing
            .joined_resource_projection(resolved)
            .map(|projection| JoinedFragmentResourceIdentity {
                owner: projection.owner,
            })
    }

    /// Borrow the original binary shell and its exact joined carrier.
    /// Retaining payload owners remains the final detach writer's operation.
    pub(super) fn joined_binary_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        self.fragment.backing.joined_binary_projection(resolved)
    }

    pub(super) fn joined_binary_semantic_view(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        self.fragment.backing.joined_binary_semantic_view(resolved)
    }

    pub(super) fn retained_binary_range(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<super::RetainedBinaryRange, super::RegionSetTermBuildRejection> {
        let projection = self
            .fragment
            .backing
            .joined_binary_projection(resolved)
            .map_err(|_| super::RegionSetTermBuildRejection::OwnerStorageInvariant)?;
        super::RetainedBinaryRange::from_fragment_projection(projection)
    }

    pub(super) fn joined_binary_observation(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<(u64, Option<BinaryRefcInfo>, bool), FragmentBuildRejection> {
        Ok(
            match self.fragment.backing.joined_binary_projection(resolved)? {
                JoinedFragmentBinaryProjection::Inline { bit_len, .. } => (bit_len, None, true),
                JoinedFragmentBinaryProjection::Leased {
                    bit_len,
                    owner,
                    bit_start,
                    ..
                } => (
                    bit_len,
                    Some(owner.refc_info()),
                    bit_start.is_multiple_of(8),
                ),
            },
        )
    }

    pub(super) fn retained_binary_lease_observation(
        &self,
    ) -> Result<FragmentBinaryLeaseObservation, FragmentBuildRejection> {
        self.fragment.backing.retained_binary_lease_observation()
    }

    /// Project one manifest-joined local MagicRef as a copied numeric shell.
    pub(super) fn joined_local_magic_identity(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection> {
        self.fragment.backing.joined_local_magic_identity(resolved)
    }

    pub(super) fn joined_external_identity_semantic(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        self.fragment
            .backing
            .joined_external_identity_semantic(resolved)
    }

    pub(super) fn clone_external_identity_for_portable(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<B5ExternalIdentityHandoff>, FragmentBuildRejection> {
        self.fragment
            .backing
            .clone_external_identity_for_b5(resolved)
    }

    pub(super) fn joined_magic_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentMagicProjection<'_>, FragmentBuildRejection> {
        self.fragment.backing.joined_magic_projection(resolved)
    }

    pub(super) fn borrow_persistent_map_for_lexical(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&PersistentMapStore>, FragmentBuildRejection> {
        self.fragment
            .backing
            .persistent_map_owner(resolved)
            .map(|owner| owner.map(Arc::as_ref))
    }

    pub(super) fn clone_persistent_map_for_portable(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, FragmentBuildRejection> {
        self.fragment.backing.clone_persistent_map_for_b5(resolved)
    }

    pub(super) fn has_persistent_map(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<bool, FragmentBuildRejection> {
        Ok(self
            .fragment
            .backing
            .persistent_map_owner(resolved)?
            .is_some())
    }

    pub(super) fn vm(&self) -> &VmIdentityDomain {
        self.fragment.backing.vm()
    }

    pub(super) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.fragment.backing.vm().same_vm(vm)
    }

    pub(super) fn shares_backing_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.fragment.backing, &other.fragment.backing)
    }

    pub(super) fn same_storage(&self, other: &Self) -> bool {
        self.shares_backing_with(other) && self.root.same_identity(&other.root)
    }

    pub(super) fn backing_strong_count(&self) -> usize {
        Arc::strong_count(&self.fragment.backing)
    }

    pub(super) fn retained_requested_bytes(&self) -> u64 {
        self.fragment.backing.retained_requested_bytes()
    }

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

    fn into_matching_root(mut self, root_id: &RootId) -> Option<SharedFragmentRoot> {
        let index = self
            .roots
            .iter()
            .position(|root| root.root.same_identity(root_id))?;
        Some(self.roots.swap_remove(index))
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

/// One immutable literal source shared by module generations and persistent
/// bindings.
///
/// The source retains its complete Fragment backing and publication roots.
/// A process may retain this area through one typed binding and project exact
/// public objects by their original word offsets. Admission claims are
/// source-qualified and move-only so retirement can close new imports before
/// it waits for preparations already in progress.
#[doc(hidden)]
#[derive(Clone)]
pub struct ResidentLiteralArea {
    inner: Arc<ResidentLiteralAreaInner>,
}

/// A CLA field role qualified by its original process allocation visitor.
/// Private map starts remain internal copy selections, never owned BEAM terms.
pub(in crate::execution_word) enum LiteralAreaCopySelection {
    Public(ResolvedFragmentRoot),
    PrivateMapNode(ResolvedFragmentRoot),
}

struct ResidentLiteralAreaInner {
    fragment: SharedImmutableFragment,
    roots: Box<[ResolvedFragmentRoot]>,
    root_ids: Box<[RootId]>,
    root_semantic_words: Box<[u64]>,
    segment: SegmentId,
    original_semantic_words: u64,
    original_physical_words: u64,
    admissions: Mutex<ResidentLiteralAreaAdmissionState>,
}

#[derive(Default)]
struct ResidentLiteralAreaAdmissionState {
    publication: ResidentLiteralAreaPublicationState,
    outstanding: usize,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ResidentLiteralAreaPublicationState {
    #[default]
    Prepared,
    Live,
    Retiring,
}

/// A prepared import's move-only claim on one exact literal source.
///
/// The claim retains the area until the consumer either publishes a resident
/// binding or drops the rejected preparation. It is not an ordinary object
/// reference and cannot be cloned or retargeted to equal bytes.
#[doc(hidden)]
#[must_use = "a literal-area admission must publish or withdraw"]
pub struct ResidentLiteralAreaAdmission {
    area: ResidentLiteralArea,
}

impl fmt::Debug for ResidentLiteralAreaAdmission {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("ResidentLiteralAreaAdmission(..)")
    }
}

impl Drop for ResidentLiteralAreaAdmission {
    fn drop(&mut self) {
        let mut state = self
            .area
            .inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.outstanding = state
            .outstanding
            .checked_sub(1)
            .expect("a literal-area admission releases once");
    }
}

impl ResidentLiteralAreaAdmission {
    /// Borrow the exact source protected by this in-flight admission.
    #[must_use]
    pub fn area(&self) -> &ResidentLiteralArea {
        &self.area
    }

    /// Release the transient admission after the destination holder and
    /// publication boundary have either committed or fully rolled back.
    ///
    /// The returned handle retains the immutable area for the installed
    /// process binding. Dropping this claim lets a retiring publisher proceed
    /// to its exact target snapshot.
    #[doc(hidden)]
    #[must_use]
    pub fn into_published_area(self) -> ResidentLiteralArea {
        self.area.clone()
    }
}

/// Pointer-identity qualification shared by one activated module literal
/// Fragment and its resident area, without a strong backedge from that area.
#[derive(Default)]
pub(in crate::execution_word) struct ModuleLiteralSourceQualification {
    area: OnceLock<Weak<ResidentLiteralAreaInner>>,
}

impl ModuleLiteralSourceQualification {
    pub(in crate::execution_word) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub(in crate::execution_word) fn bind_area(
        &self,
        area: &ResidentLiteralArea,
    ) -> Result<(), FragmentBuildRejection> {
        self.area
            .set(Arc::downgrade(&area.inner))
            .map_err(|_| FragmentBuildRejection::ManifestMetadata)
    }

    pub(in crate::execution_word) fn resident_area(&self) -> Option<ResidentLiteralArea> {
        self.area
            .get()?
            .upgrade()
            .map(|inner| ResidentLiteralArea { inner })
    }
}

impl ResidentLiteralArea {
    /// Count one checked selection's public values through the same
    /// source-qualified sharing calculation used by module literal admission.
    /// Private HAMT node words are accounted by the typed map-node visitor at
    /// the process binding, which owns their PublicValue and PrivateMapLink roles.
    pub(in crate::execution_word) fn internal_public_semantic_words(
        &self,
        roots: &[ResolvedFragmentRoot],
    ) -> Result<Option<u64>, super::persistent_map_store::PersistentMapRejection> {
        if roots.is_empty() {
            return Ok(Some(0));
        }
        if let [root] = roots
            && let Some(index) = self.root_index(*root)
        {
            return Ok(self.root_semantic_words(index));
        }
        let mut selected = Vec::new();
        selected.try_reserve_exact(roots.len()).map_err(|_| {
            super::persistent_map_store::PersistentMapRejection::Storage {
                stage: "retired literal public size roots",
            }
        })?;
        for &coordinate in roots {
            let root = self.select_internal_root(coordinate).ok_or(
                super::persistent_map_store::PersistentMapRejection::InvalidFragmentProjection,
            )?;
            selected.push(PersistentRoot::from_module_literal_fragment(root));
        }
        let forest =
            super::persistent_map_store::PersistentSemanticForest::from_module_literal_roots(
                selected,
                &[],
            )?;
        super::persistent_map_store::module_literal_area_words(&forest)
    }

    /// Prepare one exact selected-area source cohort for the original unread
    /// Message copy. Public values and typed private map links share the same
    /// Fragment graph and one destination alias memo.
    pub(in crate::execution_word) fn prepare_retired_message_copy(
        &self,
        selections: &[LiteralAreaCopySelection],
    ) -> Result<
        PreparedOwnedTermImportBatch,
        OwnedTermImportBatchPreparationRejection<core::convert::Infallible>,
    > {
        if selections.is_empty() {
            return Err(OwnedTermImportBatchPreparationRejection::Empty);
        }
        if !self.is_retiring() || self.outstanding_admissions() != 0 {
            return Err(OwnedTermImportBatchPreparationRejection::InvalidSharedRoot);
        }
        let mut roots = Vec::new();
        let mut roles = Vec::new();
        roots
            .try_reserve_exact(selections.len())
            .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
        roles
            .try_reserve_exact(selections.len())
            .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
        if roots.capacity() != selections.len() || roles.capacity() != selections.len() {
            return Err(OwnedTermImportBatchPreparationRejection::Storage);
        }
        let backing = self.inner.fragment.backing.fragment_storage();
        for selection in selections {
            let (root, private) = match selection {
                LiteralAreaCopySelection::Public(root) => (*root, false),
                LiteralAreaCopySelection::PrivateMapNode(root) => (*root, true),
            };
            if root.segment_offset().0 != self.inner.segment
                || backing.resolve_location(root.root_location()) != Some(root)
                || backing
                    .is_private_map_allocation(root)
                    .map_err(|_| OwnedTermImportBatchPreparationRejection::InvalidSharedRoot)?
                    != private
            {
                return Err(OwnedTermImportBatchPreparationRejection::InvalidSharedRoot);
            }
            roles.push(PreparedOwnedTermImportRole::SharedRoot {
                source: 0,
                root: roots.len(),
            });
            roots.push(root);
        }
        let mut shared = Vec::new();
        shared
            .try_reserve_exact(1)
            .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
        if shared.capacity() != 1 {
            return Err(OwnedTermImportBatchPreparationRejection::Storage);
        }
        shared.push(PreparedSharedOwnedTermImport {
            source: PreparedSharedOwnedTermImportSource::Fragment {
                fragment: self.inner.fragment.clone(),
                roots: roots.into_boxed_slice(),
                persistent_value_source: None,
            },
        });
        Ok(PreparedOwnedTermImportBatch {
            incoming_message_copy: Some(IncomingOwnedMessageCopy {
                allocation: Some(super::RegionSetIncomingMessageAllocation::new(0)),
                payload: None,
                retiring_fragment: Some(self.fragment_identity()),
            }),
            roles: roles.into_boxed_slice(),
            shared: shared.into_boxed_slice(),
        })
    }

    /// Prepare one source area from roots published out of the same Fragment.
    ///
    /// The supplied semantic quantity is the complete original area size
    /// calculated by the publication planner. The physical extent comes from
    /// the exact sealed source segment. Retained roots are reduced to checked
    /// coordinates under one shared Fragment owner before publication.
    pub(in crate::execution_word) fn from_roots(
        roots: Vec<SharedFragmentRoot>,
        original_semantic_words: u64,
        root_semantic_words: Box<[u64]>,
    ) -> Result<Self, ResidentLiteralAreaBuildRejection> {
        let Some(first) = roots.first() else {
            return Err(ResidentLiteralAreaBuildRejection::EmptyRoots);
        };
        if root_semantic_words.len() != roots.len() {
            return Err(ResidentLiteralAreaBuildRejection::InvalidRoot);
        }
        let fragment = first.fragment.clone();
        let mut coordinates = Vec::new();
        coordinates
            .try_reserve_exact(roots.len())
            .map_err(|_| ResidentLiteralAreaBuildRejection::Allocation)?;
        let mut root_ids = Vec::new();
        root_ids
            .try_reserve_exact(roots.len())
            .map_err(|_| ResidentLiteralAreaBuildRejection::Allocation)?;
        let mut segment = None;
        for root in &roots {
            if !Arc::ptr_eq(&fragment.backing, &root.fragment.backing) {
                return Err(ResidentLiteralAreaBuildRejection::MixedBacking);
            }
            let coordinate = root
                .resolve()
                .map_err(|_| ResidentLiteralAreaBuildRejection::InvalidRoot)?;
            let (root_segment, _) = coordinate.segment_offset();
            if segment.is_some_and(|selected| selected != root_segment) {
                return Err(ResidentLiteralAreaBuildRejection::MultipleSegments);
            }
            segment = Some(root_segment);
            coordinates.push(coordinate);
            root_ids.push(root.root.clone());
        }
        let segment = segment.expect("a nonempty area has a source segment");
        let original_physical_words = fragment
            .backing
            .fragment_storage()
            .segment_published_words(segment)
            .ok_or(ResidentLiteralAreaBuildRejection::InvalidRoot)?;
        drop(roots);
        Ok(Self {
            inner: Arc::new(ResidentLiteralAreaInner {
                fragment,
                roots: coordinates.into_boxed_slice(),
                root_ids: root_ids.into_boxed_slice(),
                root_semantic_words,
                segment,
                original_semantic_words,
                original_physical_words,
                admissions: Mutex::new(ResidentLiteralAreaAdmissionState {
                    publication: ResidentLiteralAreaPublicationState::Prepared,
                    outstanding: 0,
                }),
            }),
        })
    }

    /// Complete original semantic heap words represented by this source.
    #[must_use]
    pub fn original_semantic_words(&self) -> u64 {
        self.inner.original_semantic_words
    }

    /// Complete original physical word extent copied when this source retires.
    #[must_use]
    pub fn original_physical_words(&self) -> u64 {
        self.inner.original_physical_words
    }

    /// Admit one preparation while this exact source remains live.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentLiteralAreaAdmissionRejection::Retiring`] once the
    /// publisher closes admission, or `CounterOverflow` if admission custody
    /// cannot be represented.
    pub fn try_admit(
        &self,
    ) -> Result<ResidentLiteralAreaAdmission, ResidentLiteralAreaAdmissionRejection> {
        let mut state = self
            .inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.publication {
            ResidentLiteralAreaPublicationState::Prepared => {
                return Err(ResidentLiteralAreaAdmissionRejection::NotPublished);
            }
            ResidentLiteralAreaPublicationState::Retiring => {
                return Err(ResidentLiteralAreaAdmissionRejection::Retiring);
            }
            ResidentLiteralAreaPublicationState::Live => {}
        }
        state.outstanding = state
            .outstanding
            .checked_add(1)
            .ok_or(ResidentLiteralAreaAdmissionRejection::CounterOverflow)?;
        Ok(ResidentLiteralAreaAdmission { area: self.clone() })
    }

    /// Enable imports after the runtime has reserved this source's publisher.
    ///
    /// A standalone area has no publisher to enable it and remains copy-only.
    /// The area can transition from Prepared to Live once; retirement is
    /// permanent.
    ///
    /// # Errors
    /// Returns `AlreadyPublished` after a prior enable, or `Retiring` after
    /// the publisher has closed admission.
    pub fn enable_admission(&self) -> Result<(), ResidentLiteralAreaAdmissionRejection> {
        let mut state = self
            .inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match state.publication {
            ResidentLiteralAreaPublicationState::Prepared => {
                state.publication = ResidentLiteralAreaPublicationState::Live;
                Ok(())
            }
            ResidentLiteralAreaPublicationState::Live => {
                Err(ResidentLiteralAreaAdmissionRejection::AlreadyPublished)
            }
            ResidentLiteralAreaPublicationState::Retiring => {
                Err(ResidentLiteralAreaAdmissionRejection::Retiring)
            }
        }
    }

    /// Permanently stop new imports from this source.
    pub fn close_admission(&self) {
        let mut state = self
            .inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.publication = ResidentLiteralAreaPublicationState::Retiring;
    }

    /// Number of preparations that have not published or withdrawn.
    #[must_use]
    pub fn outstanding_admissions(&self) -> usize {
        self.inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .outstanding
    }

    pub(in crate::execution_word) fn admission_identity(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    /// Whether a runtime publisher has enabled new admissions.
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .publication
            == ResidentLiteralAreaPublicationState::Live
    }

    /// Whether the publisher has permanently closed new area admissions.
    #[must_use]
    pub fn is_retiring(&self) -> bool {
        self.inner
            .admissions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .publication
            == ResidentLiteralAreaPublicationState::Retiring
    }

    /// Number of original publication roots retained by this area.
    #[must_use]
    pub fn root_count(&self) -> usize {
        self.inner.roots.len()
    }

    /// Return the independently measured semantic size of one published root.
    ///
    /// Repeated references to a literal root each use this amount when
    /// preparing message-copy work. The complete area census remains
    /// sharing-aware across roots.
    #[must_use]
    pub fn root_semantic_words(&self, index: usize) -> Option<u64> {
        self.inner.root_semantic_words.get(index).copied()
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn backing_strong_count(&self) -> usize {
        self.inner.fragment.strong_count()
    }

    /// Whether two handles retain the same published source area.
    ///
    /// Equal contents from separate publications are distinct sources.
    #[must_use]
    pub fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.inner, &other.inner)
    }

    // A live Area binding retains the allocation; the key grants no access.
    pub(in crate::execution_word) fn source_key(&self) -> usize {
        Arc::as_ptr(&self.inner) as usize
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn root_coordinate(
        &self,
        index: usize,
    ) -> Option<ResolvedFragmentRoot> {
        self.inner.roots.get(index).copied()
    }

    pub(in crate::execution_word) fn root_index(
        &self,
        coordinate: ResolvedFragmentRoot,
    ) -> Option<usize> {
        self.inner
            .roots
            .iter()
            .position(|candidate| *candidate == coordinate)
    }

    #[cfg(test)]
    pub(in crate::execution_word) fn select_root(
        &self,
        index: usize,
    ) -> Option<SharedFragmentRoot> {
        self.select_internal_root(*self.inner.roots.get(index)?)
    }

    /// Select one checked object locus within the immutable area.
    ///
    /// Area children keep their original Fragment coordinates. This creates a
    /// purpose-local root capability for copying that exact object without
    /// adding it to the area's published root set.
    pub(in crate::execution_word) fn select_internal_root(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Option<SharedFragmentRoot> {
        let location = resolved.root_location();
        let backing = self.inner.fragment.backing.fragment_storage();
        if backing.resolve_location(location) != Some(resolved) {
            return None;
        }
        let mut root = self.inner.root_ids.first()?.clone();
        root.selector = location.same_backing_selector();
        Some(SharedFragmentRoot {
            fragment: self.inner.fragment.clone(),
            root,
        })
    }

    /// Resolve an exact boxed or cons object start addressed through this
    /// area's process binding. The binding owner validates the slot and its
    /// generation before calling this coordinate-only projection.
    pub(in crate::execution_word) fn resolve_external_root(
        &self,
        reference: super::ExternalReference,
    ) -> Option<ResolvedFragmentRoot> {
        let shape = match reference.kind() {
            ExternalKind::Boxed => FragmentRootShape::Boxed,
            ExternalKind::Cons => FragmentRootShape::Cons,
        };
        let offset = WordOffset::new(reference.word_offset()).ok()?;
        let location =
            FragmentRootLocation::from_region_set_detach(shape, self.inner.segment, offset);
        self.fragment_storage().resolve_location(location)
    }

    pub(in crate::execution_word) fn resolve_external_root_and_words(
        &self,
        reference: super::ExternalReference,
    ) -> Option<(
        ResolvedFragmentRoot,
        &[super::fragment_storage::FragmentStorageWord],
    )> {
        let shape = match reference.kind() {
            ExternalKind::Boxed => FragmentRootShape::Boxed,
            ExternalKind::Cons => FragmentRootShape::Cons,
        };
        let offset = WordOffset::new(reference.word_offset()).ok()?;
        let location =
            FragmentRootLocation::from_region_set_detach(shape, self.inner.segment, offset);
        self.fragment_storage().resolve_location_and_words(location)
    }

    pub(in crate::execution_word) fn resolve_public_external_root_and_words(
        &self,
        reference: super::ExternalReference,
    ) -> Option<(
        ResolvedFragmentRoot,
        &[super::fragment_storage::FragmentStorageWord],
    )> {
        let shape = match reference.kind() {
            ExternalKind::Boxed => FragmentRootShape::Boxed,
            ExternalKind::Cons => FragmentRootShape::Cons,
        };
        let offset = WordOffset::new(reference.word_offset()).ok()?;
        let location =
            FragmentRootLocation::from_region_set_detach(shape, self.inner.segment, offset);
        self.fragment_storage()
            .sealed_public_location_and_words(location)
    }

    /// Re-encode one checked immutable-area object through its current process
    /// binding. Private callers retain the source-qualified root kind.
    pub(in crate::execution_word) fn external_word_for_root(
        &self,
        one_based_binding_slot: u32,
        root: ResolvedFragmentRoot,
    ) -> Option<ExecutionWord> {
        if root.segment() != self.inner.segment.get() {
            return None;
        }
        let kind = match root.root_shape() {
            FragmentRootShape::Boxed => ExternalKind::Boxed,
            FragmentRootShape::Cons => ExternalKind::Cons,
        };
        ExecutionWord::external(kind, one_based_binding_slot, root.word_offset()).ok()
    }

    /// Borrow one exact checked immutable object span for typed graph readers.
    pub(in crate::execution_word) fn object_words(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Option<&[super::fragment_storage::FragmentStorageWord]> {
        if root.segment() != self.inner.segment.get() {
            return None;
        }
        self.fragment_storage().detach_object_words(root).ok()
    }

    /// Whether one checked immutable-area object start can be exposed as a
    /// public BEAM value through a process binding. Private map allocations
    /// remain available only through the typed map visitor.
    pub(in crate::execution_word) fn contains_public_root(
        &self,
        root: ResolvedFragmentRoot,
    ) -> bool {
        root.segment() == self.inner.segment.get()
            && self
                .fragment_storage()
                .is_private_map_allocation(root)
                .is_ok_and(|private| !private)
    }

    pub(in crate::execution_word) fn fragment_storage(&self) -> &FragmentBackingV1 {
        self.inner.fragment.backing.fragment_storage()
    }

    pub(in crate::execution_word) fn module_literal_map_lineage(
        &self,
    ) -> Option<&ModuleLiteralMapLineage> {
        self.inner.fragment.backing.module_literal_map_lineage()
    }

    pub(in crate::execution_word) fn joined_resource_identity(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, FragmentBuildRejection> {
        self.inner
            .fragment
            .backing
            .joined_resource_projection(root)
            .map(|projection| JoinedFragmentResourceIdentity {
                owner: projection.owner,
            })
    }

    /// Borrow the binary's original backing without creating an owned root.
    pub(in crate::execution_word) fn joined_binary_projection(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        self.inner.fragment.backing.joined_binary_projection(root)
    }

    #[inline]
    pub(in crate::execution_word) fn contains_public_reference(
        &self,
        reference: super::FragmentReference,
    ) -> bool {
        reference.segment() == self.inner.segment
            && self.fragment_storage().contains_public_reference(reference)
    }

    pub(in crate::execution_word) fn joined_binary_semantic_view(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        self.inner
            .fragment
            .backing
            .joined_binary_semantic_view(root)
    }

    pub(in crate::execution_word) fn joined_local_magic_identity(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection> {
        self.inner
            .fragment
            .backing
            .joined_local_magic_identity(root)
    }

    pub(in crate::execution_word) fn joined_external_identity_semantic(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        self.inner
            .fragment
            .backing
            .joined_external_identity_semantic(root)
    }

    pub(in crate::execution_word) fn materialize_fun_creator(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<Pid>, FragmentBuildRejection> {
        let fun = self
            .fragment_storage()
            .fun_projection(root)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        fun.creator
            .map(
                |creator| match creator.materialize(self.inner.fragment.backing.vm()) {
                    LocalIdentityMaterialization::Pid(pid) => Ok(pid),
                    _ => Err(FragmentBuildRejection::ManifestMetadata),
                },
            )
            .transpose()
    }

    pub(in crate::execution_word) fn clone_external_identity_for_term(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<B5ExternalIdentityHandoff>, FragmentBuildRejection> {
        if let Some(identity) = self
            .inner
            .fragment
            .backing
            .clone_external_identity_for_b5(root)?
        {
            return Ok(Some(identity));
        }
        let payload = self
            .fragment_storage()
            .identity_projection(root)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        let identity = match payload.materialize(self.inner.fragment.backing.vm()) {
            LocalIdentityMaterialization::Ref(identity) => B5ExternalIdentityHandoff::Ref(identity),
            LocalIdentityMaterialization::Port(identity) => {
                B5ExternalIdentityHandoff::Port(identity)
            }
            LocalIdentityMaterialization::Pid(identity) => B5ExternalIdentityHandoff::Pid(identity),
        };
        Ok(Some(identity))
    }

    pub(in crate::execution_word) fn joined_magic_projection(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentMagicProjection<'_>, FragmentBuildRejection> {
        self.inner.fragment.backing.joined_magic_projection(root)
    }

    pub(in crate::execution_word) fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.inner.fragment.identity()
    }

    pub(in crate::execution_word) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.inner.fragment.backing.vm().same_vm(vm)
    }

    pub(in crate::execution_word) fn segment(&self) -> SegmentId {
        self.inner.segment
    }
}

impl fmt::Debug for ResidentLiteralArea {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ResidentLiteralArea")
            .field("identity", &self.fragment_identity())
            .field("roots", &self.root_count())
            .finish_non_exhaustive()
    }
}

/// Failure to create an area from one exact publication cohort.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentLiteralAreaBuildRejection {
    /// At least one publication root is required.
    EmptyRoots,
    /// Roots came from different immutable Fragment backings.
    MixedBacking,
    /// One area currently addresses one Fragment segment.
    MultipleSegments,
    /// A published root did not resolve under its backing.
    InvalidRoot,
    /// Root coordinate storage could not be reserved.
    Allocation,
}

impl fmt::Display for ResidentLiteralAreaBuildRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::EmptyRoots => "a literal area requires at least one publication root",
            Self::MixedBacking => "literal area roots must share one Fragment backing",
            Self::MultipleSegments => "literal area roots must share one Fragment segment",
            Self::InvalidRoot => "a literal area root does not resolve under its backing",
            Self::Allocation => "literal area root coordinates could not be reserved",
        })
    }
}

impl std::error::Error for ResidentLiteralAreaBuildRejection {}

/// Failure to claim an immutable source for a resident import.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentLiteralAreaAdmissionRejection {
    /// The runtime has not yet published a reserved source publisher.
    NotPublished,
    /// The source publisher has withdrawn area admission.
    Retiring,
    /// The publisher already enabled this source.
    AlreadyPublished,
    /// The in-flight admission count is exhausted.
    CounterOverflow,
}

impl fmt::Display for ResidentLiteralAreaAdmissionRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(match self {
            Self::NotPublished => "literal area has no published runtime publisher",
            Self::Retiring => "literal area is retiring",
            Self::AlreadyPublished => "literal area publisher was already enabled",
            Self::CounterOverflow => "literal area admission count is exhausted",
        })
    }
}

impl std::error::Error for ResidentLiteralAreaAdmissionRejection {}

impl fmt::Debug for SharedFragmentRootGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SharedFragmentRootGroup")
            .field("roots", &self.len())
            .finish_non_exhaustive()
    }
}

enum FragmentHeapCopyRootSelection {
    All,
    One(ResolvedFragmentRoot),
    Batch {
        roots: [Option<ResolvedFragmentRoot>; 2],
        len: usize,
    },
    OwnedCohort(Box<[ResolvedFragmentRoot]>),
    PersistentValueCohort {
        roots: Box<[ResolvedFragmentRoot]>,
        origin: ImmutableLiteralSourceOrigin,
        // Finite publication custody, not an additional resident tracing root.
        source: Arc<PersistentTermValueSource>,
    },
    ModuleLiteralCohort {
        roots: Box<[ResolvedFragmentRoot]>,
        hamt_states: Box<[Option<usize>]>,
        hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>,
        origin: Option<ImmutableLiteralSourceOrigin>,
    },
}

pub(super) struct FragmentHeapCopyTransit {
    backing: Option<FragmentHeapCopyBacking>,
    destination: FragmentHeapCopyBinding,
    roots: FragmentHeapCopyRootSelection,
}

#[allow(
    clippy::large_enum_variant,
    reason = "retain move-only Fragment custody without allocating during transfer or refusal"
)]
enum FragmentHeapCopyBacking {
    Unique(SealedFragmentBacking),
    Shared(SharedImmutableFragment),
}

impl FragmentHeapCopyBacking {
    fn backing(&self) -> &SealedFragmentBacking {
        match self {
            Self::Unique(backing) => backing,
            Self::Shared(fragment) => &fragment.backing,
        }
    }
}

struct FragmentHeapCopyTerminal {
    backing: Option<FragmentHeapCopyBacking>,
    roots: FragmentHeapCopyRootSelection,
}

impl FragmentHeapCopyTerminal {
    fn new(backing: SealedFragmentBacking) -> Self {
        Self {
            backing: Some(FragmentHeapCopyBacking::Unique(backing)),
            roots: FragmentHeapCopyRootSelection::All,
        }
    }

    fn from_owner(backing: FragmentHeapCopyBacking) -> Self {
        Self {
            backing: Some(backing),
            roots: FragmentHeapCopyRootSelection::All,
        }
    }

    #[cfg(any(test, feature = "test-observability"))]
    fn backing(&self) -> &SealedFragmentBacking {
        self.backing
            .as_ref()
            .map(FragmentHeapCopyBacking::backing)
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
            #[cfg(any(test, feature = "test-observability"))]
            let backing = self.backing();
            #[cfg(any(test, feature = "test-observability"))]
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
            retirement_panicked: retire_fragment_heap_copy_roots(&mut self.roots)
                | retire_fragment_heap_copy_owner(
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
        let _ = retire_fragment_heap_copy_roots(&mut self.roots);
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_owner(backing);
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
    backing: Option<FragmentHeapCopyBacking>,
    roots: FragmentHeapCopyRootSelection,
    persistent_borrows: OnceLock<Vec<PreparedPersistentLiteralBorrow>>,
}

// One final destination attempt chooses borrowing once per binding. Reading
// retirement again while authoring its children could split lease and origin
// metadata. These cells retain no source values or user destructors.
struct PreparedPersistentLiteralBorrow {
    area: ResidentLiteralArea,
    eligible: bool,
    admission: Option<ResidentLiteralAreaAdmission>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LiteralAreaBorrowPreparationRejection {
    Allocation,
    AdmissionOverflow,
}

pub(super) struct FragmentHeapCopyAdmissionFailure {
    pub(super) rejection: FragmentHeapCopyAdmissionRejection,
    pub(super) retirement_panicked: bool,
}

pub(super) struct FragmentHeapCopyClockFailure {
    pub(super) retirement_panicked: bool,
    pub(super) accounting_panicked: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ModuleLiteralInternalRootRejection {
    SourceNotShared,
    MissingLineage,
    UnknownLocus,
    InvalidRoot,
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
    pub(super) fn matches_shared_import_source(
        &self,
        root: &SharedFragmentRoot,
        persistent: Option<&Arc<PersistentTermValueSource>>,
    ) -> bool {
        match self.backing.as_ref() {
            Some(FragmentHeapCopyBacking::Shared(fragment)) => same_shared_import_binding(
                fragment,
                self.persistent_value_source(),
                &root.fragment,
                persistent,
            ),
            Some(FragmentHeapCopyBacking::Unique(_)) | None => false,
        }
    }

    fn backing(&self) -> &SealedFragmentBacking {
        self.backing
            .as_ref()
            .map(FragmentHeapCopyBacking::backing)
            .expect("a live heap-copy source owns one Fragment backing")
    }

    pub(super) fn storage(&self) -> &FragmentBackingV1 {
        self.backing().fragment_storage()
    }

    pub(super) fn module_literal_map_lineage(&self) -> Option<&ModuleLiteralMapLineage> {
        self.backing().module_literal_map_lineage()
    }

    /// Mint one exact shared capability for a compound map child declared by
    /// this module-literal backing's immutable lineage.
    ///
    /// This is a clone-like operation inside one admitted heap-copy source,
    /// not a complete public root-batch publication. The consuming copy plan
    /// reports the transient owner clone with its other HAMT preparation work.
    pub(super) fn mint_module_literal_internal_root(
        &self,
        locus: ResolvedFragmentRoot,
    ) -> Result<SharedFragmentRoot, ModuleLiteralInternalRootRejection> {
        let owner = match self.backing.as_ref() {
            Some(FragmentHeapCopyBacking::Shared(owner)) => owner,
            Some(FragmentHeapCopyBacking::Unique(_)) | None => {
                return Err(ModuleLiteralInternalRootRejection::SourceNotShared);
            }
        };
        let lineage = owner
            .backing
            .module_literal_map_lineage()
            .ok_or(ModuleLiteralInternalRootRejection::MissingLineage)?;
        let declared_root_count = usize::try_from(owner.backing.root_group.roots.count().get())
            .map_err(|_| ModuleLiteralInternalRootRejection::InvalidRoot)?;
        if !lineage.belongs_to(owner.identity(), declared_root_count) {
            return Err(ModuleLiteralInternalRootRejection::InvalidRoot);
        }
        let ordinal = lineage
            .internal_root_ordinal(locus)
            .ok_or(ModuleLiteralInternalRootRejection::UnknownLocus)?;
        let index = usize::try_from(ordinal.get() - 1)
            .map_err(|_| ModuleLiteralInternalRootRejection::InvalidRoot)?;
        if index < lineage.public_root_count() {
            return Err(ModuleLiteralInternalRootRejection::InvalidRoot);
        }
        let root = owner
            .backing
            .root_id(index)
            .ok_or(ModuleLiteralInternalRootRejection::InvalidRoot)?;
        if owner
            .backing
            .resolve_root(&root)
            .map_err(|_| ModuleLiteralInternalRootRejection::InvalidRoot)?
            != locus
        {
            return Err(ModuleLiteralInternalRootRejection::InvalidRoot);
        }
        Ok(SharedFragmentRoot {
            fragment: owner.clone(),
            root,
        })
    }

    pub(super) fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.backing().identity()
    }

    pub(super) fn vm(&self) -> &VmIdentityDomain {
        self.backing().vm()
    }

    pub(super) fn root_count(&self) -> usize {
        match &self.roots {
            FragmentHeapCopyRootSelection::All => {
                self.backing().root_group.roots.count().get() as usize
            }
            FragmentHeapCopyRootSelection::One(_) => 1,
            FragmentHeapCopyRootSelection::Batch { len, .. } => *len,
            FragmentHeapCopyRootSelection::OwnedCohort(roots)
            | FragmentHeapCopyRootSelection::PersistentValueCohort { roots, .. } => roots.len(),
            FragmentHeapCopyRootSelection::ModuleLiteralCohort { roots, .. } => roots.len(),
        }
    }

    pub(super) fn detached_module_literal_origins(&self) -> &[DetachedModuleLiteralOrigin] {
        &self.backing().detached_module_literal_origins
    }

    pub(in crate::execution_word) fn immutable_literal_source_origin(
        &self,
    ) -> Option<&ImmutableLiteralSourceOrigin> {
        match &self.roots {
            FragmentHeapCopyRootSelection::PersistentValueCohort { origin, .. } => Some(origin),
            FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                origin: Some(origin),
                ..
            } => Some(origin),
            _ => self.backing().activated_module_literal_origin.as_ref(),
        }
    }

    pub(super) fn prepare_literal_area_admissions(
        &self,
        previous: Option<&[Self]>,
    ) -> Result<(), LiteralAreaBorrowPreparationRejection> {
        if self.persistent_borrows.get().is_some() {
            return Ok(());
        }
        let direct = self.immutable_literal_source_origin();
        let detached = self.detached_module_literal_origins();
        let mut borrows = Vec::<PreparedPersistentLiteralBorrow>::new();
        let count = detached.len().saturating_add(usize::from(direct.is_some()));
        borrows
            .try_reserve_exact(count)
            .map_err(|_| LiteralAreaBorrowPreparationRejection::Allocation)?;
        if borrows.capacity() < count {
            return Err(LiteralAreaBorrowPreparationRejection::Allocation);
        }
        for origin in direct
            .into_iter()
            .chain(detached.iter().map(|entry| &entry.origin))
        {
            let Some(area) = origin.resident_area() else {
                continue;
            };
            if borrows.iter().any(|borrow| borrow.area.same_source(&area)) {
                continue;
            }
            let inherited = previous
                .into_iter()
                .flatten()
                .filter_map(|source| source.persistent_borrows.get())
                .flatten()
                .find(|borrow| borrow.area.same_source(&area));
            let (eligible, admission) = if let Some(previous) = inherited {
                (previous.eligible, None)
            } else {
                match area.try_admit() {
                    Ok(admission) => (true, Some(admission)),
                    Err(ResidentLiteralAreaAdmissionRejection::NotPublished)
                    | Err(ResidentLiteralAreaAdmissionRejection::Retiring) => (false, None),
                    Err(ResidentLiteralAreaAdmissionRejection::CounterOverflow) => {
                        return Err(LiteralAreaBorrowPreparationRejection::AdmissionOverflow);
                    }
                    Err(ResidentLiteralAreaAdmissionRejection::AlreadyPublished) => {
                        unreachable!("an import does not enable literal area admission")
                    }
                }
            };
            borrows.push(PreparedPersistentLiteralBorrow {
                area,
                eligible,
                admission,
            });
        }
        // Heap-copy planning holds the original source loan. It never races
        // another destination preparation on this invocation-local carrier.
        assert!(self.persistent_borrows.set(borrows).is_ok());
        Ok(())
    }

    pub(super) fn can_borrow_literal_origin(&self, origin: &ImmutableLiteralSourceOrigin) -> bool {
        let Some(area) = origin.resident_area() else {
            return false;
        };
        self.persistent_borrows
            .get()
            .expect("persistent literal borrowing is prepared before planning")
            .iter()
            .find(|borrow| borrow.area.same_source(&area))
            .is_some_and(|borrow| borrow.eligible)
    }

    pub(super) fn literal_area_for_origin(
        &self,
        origin: &ImmutableLiteralSourceOrigin,
    ) -> Option<&ResidentLiteralArea> {
        if !self.can_borrow_literal_origin(origin) {
            return None;
        }
        let area = origin.resident_area()?;
        self.persistent_borrows
            .get()?
            .iter()
            .find(|borrow| borrow.area.same_source(&area))
            .map(|borrow| &borrow.area)
    }

    pub(super) fn literal_area_admission_count(&self) -> usize {
        self.persistent_borrows.get().map_or(0, |borrows| {
            borrows
                .iter()
                .filter(|borrow| borrow.admission.is_some())
                .count()
        })
    }

    pub(super) fn take_literal_area_admissions(
        &mut self,
        output: &mut Vec<ResidentLiteralAreaAdmission>,
    ) {
        let Some(borrows) = self.persistent_borrows.get_mut() else {
            return;
        };
        for borrow in borrows {
            if let Some(admission) = borrow.admission.take() {
                assert!(output.len() < output.capacity());
                output.push(admission);
            }
        }
    }

    pub(super) fn borrowed_literal_source_origin(&self) -> Option<&ImmutableLiteralSourceOrigin> {
        self.immutable_literal_source_origin()
            .filter(|origin| self.can_borrow_literal_origin(origin))
    }

    pub(super) fn persistent_value_source(&self) -> Option<&Arc<PersistentTermValueSource>> {
        match &self.roots {
            FragmentHeapCopyRootSelection::PersistentValueCohort { source, .. } => Some(source),
            _ => None,
        }
    }

    pub(super) fn module_literal_hamt_states(&self) -> Option<&[Option<usize>]> {
        match &self.roots {
            FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots, hamt_states, ..
            } if roots.len() == hamt_states.len() => Some(hamt_states),
            FragmentHeapCopyRootSelection::ModuleLiteralCohort { .. }
            | FragmentHeapCopyRootSelection::All
            | FragmentHeapCopyRootSelection::One(_)
            | FragmentHeapCopyRootSelection::Batch { .. }
            | FragmentHeapCopyRootSelection::OwnedCohort(_)
            | FragmentHeapCopyRootSelection::PersistentValueCohort { .. } => None,
        }
    }

    pub(super) fn module_literal_hamt_cohort(
        &self,
    ) -> Option<&Arc<ActivatedModuleLiteralHamtCohort>> {
        match &self.roots {
            FragmentHeapCopyRootSelection::ModuleLiteralCohort { hamts, .. } => hamts.as_ref(),
            FragmentHeapCopyRootSelection::All
            | FragmentHeapCopyRootSelection::One(_)
            | FragmentHeapCopyRootSelection::Batch { .. }
            | FragmentHeapCopyRootSelection::OwnedCohort(_)
            | FragmentHeapCopyRootSelection::PersistentValueCohort { .. } => None,
        }
    }

    pub(super) fn retire_contained(mut self) -> bool {
        retire_fragment_heap_copy_roots(&mut self.roots)
            | retire_fragment_heap_copy_owner(
                self.backing
                    .take()
                    .expect("a consumed heap-copy source retires one backing"),
            )
    }

    pub(super) fn resolve_root(
        &self,
        index: usize,
    ) -> Result<ResolvedFragmentRoot, RootResolutionRejection> {
        if let FragmentHeapCopyRootSelection::One(root) = &self.roots {
            return (index == 0)
                .then_some(*root)
                .ok_or(RootResolutionRejection::UnknownRoot);
        }
        if let FragmentHeapCopyRootSelection::Batch { roots, len } = &self.roots {
            return (index < *len)
                .then(|| roots[index])
                .flatten()
                .ok_or(RootResolutionRejection::UnknownRoot);
        }
        if let FragmentHeapCopyRootSelection::OwnedCohort(roots)
        | FragmentHeapCopyRootSelection::PersistentValueCohort { roots, .. } = &self.roots
        {
            return roots
                .get(index)
                .copied()
                .ok_or(RootResolutionRejection::UnknownRoot);
        }
        if let FragmentHeapCopyRootSelection::ModuleLiteralCohort { roots, .. } = &self.roots {
            return roots
                .get(index)
                .copied()
                .ok_or(RootResolutionRejection::UnknownRoot);
        }
        let root = self
            .backing()
            .root_id(index)
            .ok_or(RootResolutionRejection::UnknownRoot)?;
        self.backing().resolve_root(&root)
    }

    pub(super) fn joined_binary_projection(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        self.backing().joined_binary_projection(root)
    }

    pub(super) fn joined_resource_projection(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceProjection<'_>, FragmentBuildRejection> {
        self.backing().joined_resource_projection(root)
    }

    pub(super) fn joined_magic_projection(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentMagicProjection<'_>, FragmentBuildRejection> {
        self.backing().joined_magic_projection(root)
    }

    pub(super) fn joined_resource_identity(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentResourceIdentity<'_>, FragmentBuildRejection> {
        self.backing()
            .joined_resource_projection(root)
            .map(|projection| JoinedFragmentResourceIdentity {
                owner: projection.owner,
            })
    }

    pub(super) fn joined_binary_semantic_view(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinarySemanticView<'_>, FragmentBuildRejection> {
        self.backing().joined_binary_semantic_view(root)
    }

    pub(super) fn joined_local_magic_identity(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentLocalMagicIdentity, JoinedFragmentLocalMagicIdentityRejection> {
        self.backing().joined_local_magic_identity(root)
    }

    pub(super) fn has_joined_external_identity(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<bool, FragmentBuildRejection> {
        self.backing()
            .external_identity_owner(root)
            .map(|owner| owner.is_some())
    }

    /// Borrow one manifest-joined ordinary External identity for Store semantics.
    pub(super) fn joined_external_identity_semantic_for_store(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<JoinedFragmentExternalIdentitySemantic<'_>>, FragmentBuildRejection> {
        self.backing().joined_external_identity_semantic(root)
    }

    pub(super) fn clone_external_identity_for_b5(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<B5ExternalIdentityHandoff>, FragmentBuildRejection> {
        self.backing().clone_external_identity_for_b5(root)
    }

    pub(super) fn clone_persistent_map_for_b5(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<Option<Arc<PersistentMapStore>>, FragmentBuildRejection> {
        if root.shape() != super::structural_fragment::FragmentObjectShape::HamtMap {
            return Ok(None);
        }
        self.backing().clone_persistent_map_for_b5(root)
    }

    pub(super) fn has_joined_persistent_map(
        &self,
        root: ResolvedFragmentRoot,
    ) -> Result<bool, FragmentBuildRejection> {
        if root.shape() != super::structural_fragment::FragmentObjectShape::HamtMap {
            return Ok(false);
        }
        self.backing()
            .persistent_map_owner(root)
            .map(|owner| owner.is_some())
    }
}

impl Drop for FragmentHeapCopySource {
    fn drop(&mut self) {
        let _ = retire_fragment_heap_copy_roots(&mut self.roots);
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_owner(backing);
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
        let roots = core::mem::replace(&mut self.roots, FragmentHeapCopyRootSelection::All);
        Ok(FragmentHeapCopySource {
            persistent_borrows: OnceLock::new(),
            backing: Some(backing),
            roots,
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
            .map(FragmentHeapCopyBacking::backing)
            .expect("a live heap-copy transit owns one backing");
        #[cfg(any(test, feature = "test-observability"))]
        let counters = &backing.domain().0.counters;
        #[cfg(any(test, feature = "test-observability"))]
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
        #[cfg(any(test, feature = "test-observability"))]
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
                    .map(FragmentHeapCopyBacking::backing)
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
            retirement_panicked: retire_fragment_heap_copy_roots(&mut self.roots)
                | retire_fragment_heap_copy_owner(
                    self.backing
                        .take()
                        .expect("a rejected heap-copy transit retires one backing"),
                ),
        }
    }

    pub(super) fn retire_contained(mut self) -> bool {
        retire_fragment_heap_copy_roots(&mut self.roots)
            | retire_fragment_heap_copy_owner(
                self.backing
                    .take()
                    .expect("a consumed heap-copy transit retires one backing"),
            )
    }

    pub(super) fn reject_destination_clock(
        mut self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        let mut terminal = FragmentHeapCopyTerminal::from_owner(
            self.backing
                .take()
                .expect("a rejected heap-copy transit owns one backing"),
        );
        terminal.roots = core::mem::replace(&mut self.roots, FragmentHeapCopyRootSelection::All);
        terminal.reject_clock(rejection)
    }
}

impl Drop for FragmentHeapCopyTransit {
    fn drop(&mut self) {
        let _ = retire_fragment_heap_copy_roots(&mut self.roots);
        if let Some(backing) = self.backing.take() {
            let _ = retire_fragment_heap_copy_owner(backing);
        }
    }
}

fn retire_fragment_heap_copy_roots(roots: &mut FragmentHeapCopyRootSelection) -> bool {
    // A module-literal HAMT cohort can retain aliases to the same backing.
    // Release it while the explicit backing remains live, then contain the
    // final backing release separately so two destructor panics cannot unwind
    // through one another.
    let roots = core::mem::replace(roots, FragmentHeapCopyRootSelection::All);
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(roots))) {
        Ok(()) => false,
        Err(payload) => {
            core::mem::forget(payload);
            true
        }
    }
}

fn retire_fragment_heap_copy_owner(backing: FragmentHeapCopyBacking) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(backing))) {
        Ok(()) => false,
        Err(payload) => {
            core::mem::forget(payload);
            true
        }
    }
}

fn retire_shared_fragment_root(root: SharedFragmentRoot) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(root))) {
        Ok(()) => false,
        Err(payload) => {
            core::mem::forget(payload);
            true
        }
    }
}

#[cfg(test)]
mod tests;
