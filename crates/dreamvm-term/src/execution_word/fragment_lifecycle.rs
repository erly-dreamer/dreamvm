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

use super::structural_fragment::FragmentBox;
use core::marker::PhantomData;
use dreamvm_alloc::capture_allocator;
#[cfg(test)]
use std::cell::Cell;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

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
    FragmentGenerationMintError, LocalReferenceProjectionRejection, ValidatedLocalIdentityPayload,
};
use crate::{AtomIndex, MagicPayload, Pid, Port, Ref, ResourceRef, VmIdentityDomain};

use super::MAX_EXECUTION_EXTERNAL_OWNER_SLOT;
#[cfg(test)]
use super::StructuralFragmentSealReport;
use super::persistent_map::PersistentRoot;
use super::persistent_map_store::{
    ModuleLiteralMapLineage, ModuleLiteralMapLineageOwner, ModuleLiteralMapRepresentation,
    PersistentMapStore,
};
use super::structural_fragment::{
    FragmentBinaryProjection, FragmentManifestProjection, FragmentNumericProjection,
    FragmentObjectShape, FragmentProjectionRejection, ResolvedFragmentRoot,
    ValidatedFragmentRootTable,
};
use super::term_domain::{
    ActivatedModuleLiteralHamtCohort, FragmentHeapCopyBinding, FragmentHeapCopyBindingRejection,
    FragmentHeapCopyDestination, TermDomainClockRejection,
};
use super::{
    ExecutionWord, ExecutionWordError, FragmentBackingRejection, FragmentBackingV1,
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

#[cfg(test)]
std::thread_local! {
    static POST_JOIN_LIFECYCLE_FAULT: Cell<bool> = const { Cell::new(false) };
    static SHARED_ROOT_PUBLICATION_FAULT_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
    static MANIFEST_JOIN_STORAGE_FAULT: Cell<bool> = const { Cell::new(false) };
    static RESOURCE_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    static RESOURCE_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    static MAGIC_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    static MAGIC_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    static EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    static EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    static OWNED_TERM_COHORT_STORAGE_FAULT: Cell<Option<OwnedTermCohortStorageFault>> = const {
        Cell::new(None)
    };
    static CONTAINED_BINARY_OWNER_DROP_FAULT: std::cell::RefCell<Option<Arc<AtomicU64>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OwnedTermCohortStorageFault {
    Retained,
    PreparedRoles,
    PreparedRoots,
}

#[cfg(test)]
fn arm_owned_term_cohort_storage_fault(point: OwnedTermCohortStorageFault) {
    OWNED_TERM_COHORT_STORAGE_FAULT.with(|armed| armed.set(Some(point)));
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

#[cfg(test)]
struct ContainedOwnerPanicPayload(Arc<AtomicU64>);

#[cfg(test)]
impl Drop for ContainedOwnerPanicPayload {
    fn drop(&mut self) {
        increment(&self.0, "contained owner panic payload drop");
        panic!("hostile contained owner panic payload drop");
    }
}

#[cfg(test)]
fn arm_contained_binary_owner_drop_fault(payload_drops: Arc<AtomicU64>) {
    CONTAINED_BINARY_OWNER_DROP_FAULT.with(|armed| {
        assert!(
            armed.borrow_mut().replace(payload_drops).is_none(),
            "contained owner fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_manifest_join_storage_fault() {
    MANIFEST_JOIN_STORAGE_FAULT.with(|armed| {
        assert!(!armed.replace(true), "manifest join fault already armed");
    });
}

#[cfg(test)]
fn arm_resource_owner_box_reserve_fault() {
    RESOURCE_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "Resource owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_resource_owner_box_capacity_fault() {
    RESOURCE_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "Resource owner box capacity fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_magic_owner_box_reserve_fault() {
    MAGIC_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "MagicRef owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_magic_owner_box_capacity_fault() {
    MAGIC_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "MagicRef owner box capacity fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_external_identity_owner_box_reserve_fault() {
    EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "external identity owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
fn arm_external_identity_owner_box_capacity_fault() {
    EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "external identity owner box capacity fault already armed"
        );
    });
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
pub(super) fn arm_shared_root_publication_fault_after(published: usize) {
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

#[allow(
    dead_code,
    reason = "proof-only manifest source constructors are erased from production"
)]
enum FragmentLeaseOwner {
    Binary(BinaryOwnerLease),
    Resource(FragmentBox<ResourceRef>),
    Magic(FragmentBox<FragmentMagicOwner>),
    ExternalIdentity(FragmentBox<FragmentExternalIdentityOwner>),
    PersistentMap(Arc<PersistentMapStore>),
}

#[allow(
    dead_code,
    reason = "proof-only external identity sources are erased from production"
)]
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

#[allow(
    dead_code,
    reason = "the phase-1 manifest owner precedes its reviewed B5 copy consumer"
)]
struct FragmentMagicOwner {
    identity: Ref,
    payload: MagicPayload,
}

struct ContainedFragmentLeaseOwner(Option<FragmentLeaseOwner>);

impl ContainedFragmentLeaseOwner {
    fn binary(owner: BinaryOwnerLease) -> Self {
        Self(Some(FragmentLeaseOwner::Binary(owner)))
    }

    fn resource(owner: impl Into<FragmentBox<ResourceRef>>) -> Self {
        let owner = owner.into();
        assert_eq!(owner.len(), 1, "one Resource locus owns one manifest entry");
        Self(Some(FragmentLeaseOwner::Resource(owner)))
    }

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

    fn persistent_map(owner: Arc<PersistentMapStore>) -> Self {
        Self(Some(FragmentLeaseOwner::PersistentMap(owner)))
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
    owner: RegionSetDetachManifestOwner,
    segment: SegmentId,
    lease_word_offset: WordOffset,
}

enum RegionSetDetachManifestOwner {
    Binary(BinaryOwnerLease),
    Resource(FragmentBox<ResourceRef>),
    Magic(FragmentBox<FragmentMagicOwner>),
    ExternalIdentity(FragmentBox<FragmentExternalIdentityOwner>),
    PersistentMap(Arc<PersistentMapStore>),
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
            owner: RegionSetDetachManifestOwner::Binary(owner),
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
                owner: RegionSetDetachManifestOwner::Resource(owner),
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
                owner: RegionSetDetachManifestOwner::Magic(owner),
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
            owner: RegionSetDetachManifestOwner::ExternalIdentity(owner),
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
            owner: RegionSetDetachManifestOwner::PersistentMap(owner),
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

#[cfg(test)]
impl FragmentManifestBuilder {
    pub(super) fn acquire(
        &mut self,
        source: &FragmentBinarySourceGroup,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<ManifestLeaseId, FragmentManifestAcquireRejection> {
        if source
            .domain
            .upgrade()
            .is_none_or(|domain| !Arc::ptr_eq(&domain, &self.domain.0))
        {
            return Err(FragmentManifestAcquireRejection::ForeignDomain);
        }
        let carrier = FragmentLeaseCarrier {
            owner: source
                .owner
                .clone_binary_exact()
                .expect("binary source group retains a binary owner"),
            owner_generation: source.owner_generation,
            segment,
            lease_word_offset,
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::Binary,
            source.owner_generation,
            ManifestSegment::new(segment.get() - 1),
        );
        self.inner.acquire(metadata, carrier).map_err(|error| {
            let reason = match error.reason() {
                ManifestAcquireFailure::EntryLimit => FragmentManifestAcquireRejection::EntryLimit,
                ManifestAcquireFailure::Storage => FragmentManifestAcquireRejection::Storage,
            };
            drop(error.into_carrier());
            reason
        })
    }

    pub(super) fn acquire_resource(
        &mut self,
        source: &FragmentResourceSourceGroup,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<ManifestLeaseId, FragmentManifestAcquireRejection> {
        if source
            .domain
            .upgrade()
            .is_none_or(|domain| !Arc::ptr_eq(&domain, &self.domain.0))
        {
            return Err(FragmentManifestAcquireRejection::ForeignDomain);
        }
        let owner = exact_resource_owner_box(ContainedResourceRef::new(source.owner.get().clone()))
            .map_err(|owner| {
                drop(owner);
                FragmentManifestAcquireRejection::Storage
            })?;
        let carrier = FragmentLeaseCarrier {
            owner: ContainedFragmentLeaseOwner::resource(owner),
            owner_generation: source.owner_generation,
            segment,
            lease_word_offset,
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::Resource,
            source.owner_generation,
            ManifestSegment::new(segment.get() - 1),
        );
        self.inner.acquire(metadata, carrier).map_err(|error| {
            let reason = match error.reason() {
                ManifestAcquireFailure::EntryLimit => FragmentManifestAcquireRejection::EntryLimit,
                ManifestAcquireFailure::Storage => FragmentManifestAcquireRejection::Storage,
            };
            drop(error.into_carrier());
            reason
        })
    }

    pub(super) fn acquire_magic(
        &mut self,
        source: &FragmentMagicSourceGroup,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<ManifestLeaseId, FragmentManifestAcquireRejection> {
        if source
            .domain
            .upgrade()
            .is_none_or(|domain| !Arc::ptr_eq(&domain, &self.domain.0))
        {
            return Err(FragmentManifestAcquireRejection::ForeignDomain);
        }
        let owner = source.owner.get();
        let owner = exact_magic_owner_box(ContainedFragmentMagicOwner::new(
            owner.identity.clone(),
            owner.payload.clone(),
        ))
        .map_err(|owner| {
            drop(owner);
            FragmentManifestAcquireRejection::Storage
        })?;
        let carrier = FragmentLeaseCarrier {
            owner: ContainedFragmentLeaseOwner::magic(owner),
            owner_generation: source.owner_generation,
            segment,
            lease_word_offset,
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::Magic,
            source.owner_generation,
            ManifestSegment::new(segment.get() - 1),
        );
        self.inner.acquire(metadata, carrier).map_err(|error| {
            let reason = match error.reason() {
                ManifestAcquireFailure::EntryLimit => FragmentManifestAcquireRejection::EntryLimit,
                ManifestAcquireFailure::Storage => FragmentManifestAcquireRejection::Storage,
            };
            drop(error.into_carrier());
            reason
        })
    }

    pub(super) fn acquire_external_identity(
        &mut self,
        source: &FragmentExternalIdentitySourceGroup,
        segment: SegmentId,
        lease_word_offset: WordOffset,
    ) -> Result<ManifestLeaseId, FragmentManifestAcquireRejection> {
        if source
            .domain
            .upgrade()
            .is_none_or(|domain| !Arc::ptr_eq(&domain, &self.domain.0))
        {
            return Err(FragmentManifestAcquireRejection::ForeignDomain);
        }
        let owner =
            exact_external_identity_owner_box(source.owner.clone_exact()).map_err(|owner| {
                drop(owner);
                FragmentManifestAcquireRejection::Storage
            })?;
        let carrier = FragmentLeaseCarrier {
            owner: ContainedFragmentLeaseOwner::external_identity(owner),
            owner_generation: source.owner_generation,
            segment,
            lease_word_offset,
        };
        let metadata = ManifestLeaseMetadata::new(
            ExternalLeaseKind::ExternalIdentity,
            source.owner_generation,
            ManifestSegment::new(segment.get() - 1),
        );
        self.inner.acquire(metadata, carrier).map_err(|error| {
            let reason = match error.reason() {
                ManifestAcquireFailure::EntryLimit => FragmentManifestAcquireRejection::EntryLimit,
                ManifestAcquireFailure::Storage => FragmentManifestAcquireRejection::Storage,
            };
            drop(error.into_carrier());
            reason
        })
    }

    pub(super) fn seal(self) -> LocalFragmentManifest {
        LocalFragmentManifest {
            inner: self.inner.seal(),
        }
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

#[cfg(test)]
pub(super) struct FragmentBinarySourceGroup {
    owner: ContainedFragmentLeaseOwner,
    owner_generation: ExternalOwnerGeneration,
    domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(super) struct FragmentResourceSourceGroup {
    owner: ContainedResourceRef,
    owner_generation: ExternalOwnerGeneration,
    domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(super) struct FragmentMagicSourceGroup {
    owner: ContainedFragmentMagicOwner,
    owner_generation: ExternalOwnerGeneration,
    domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(super) struct FragmentExternalIdentitySourceGroup {
    owner: FragmentExternalIdentityOwner,
    owner_generation: ExternalOwnerGeneration,
    domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(super) struct FragmentManifestBuilder {
    inner: ManifestBuilder<FragmentLeaseCarrier>,
    domain: FragmentVmDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum FragmentBinarySourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    Owner(BinaryOwnerLeaseRejection),
}

#[cfg(test)]
pub(super) struct FragmentBinarySourceFailure {
    pub(super) storage: BinaryStorage,
    pub(super) rejection: FragmentBinarySourceRejection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum FragmentResourceSourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum FragmentMagicSourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    ForeignInternal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum FragmentExternalIdentitySourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    InternalIdentity,
}

#[derive(Debug)]
#[cfg(test)]
pub(super) struct FragmentExternalIdentitySourceFailure {
    owner: FragmentExternalIdentityOwner,
    pub(super) rejection: FragmentExternalIdentitySourceRejection,
}

#[cfg(test)]
impl FragmentExternalIdentitySourceFailure {
    fn into_owner(self) -> FragmentExternalIdentityOwner {
        self.owner
    }
}

#[cfg(test)]
pub(super) struct FragmentResourceSourceFailure {
    resource: ContainedResourceRef,
    pub(super) rejection: FragmentResourceSourceRejection,
}

#[cfg(test)]
impl FragmentResourceSourceFailure {
    pub(super) fn into_resource(self) -> ResourceRef {
        self.resource.into_resource()
    }
}

#[cfg(test)]
pub(super) struct FragmentMagicSourceFailure {
    owner: ContainedFragmentMagicOwner,
    pub(super) rejection: FragmentMagicSourceRejection,
}

#[cfg(test)]
impl FragmentMagicSourceFailure {
    pub(super) fn into_parts(self) -> (Ref, MagicPayload) {
        self.owner.into_parts()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(super) enum FragmentManifestAcquireRejection {
    ForeignDomain,
    EntryLimit,
    Storage,
}

fn exact_resource_owner_box(
    mut owner: ContainedResourceRef,
) -> Result<FragmentBox<ResourceRef>, ContainedResourceRef> {
    let mut owners = allocator_api2::vec::Vec::new_in(capture_allocator());
    #[cfg(test)]
    let injected = RESOURCE_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || RESOURCE_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    if injected || owners.try_reserve_exact(1).is_err() || owners.capacity() != 1 {
        return Err(owner);
    }
    owners.push(owner.take());
    assert_eq!(
        owners.len(),
        1,
        "one Resource locus owns one manifest entry"
    );
    assert_eq!(owners.capacity(), 1, "exact Resource owner box stays exact");
    Ok(owners.into_boxed_slice().into())
}

fn exact_magic_owner_box(
    mut owner: ContainedFragmentMagicOwner,
) -> Result<FragmentBox<FragmentMagicOwner>, ContainedFragmentMagicOwner> {
    let mut owners = allocator_api2::vec::Vec::new_in(capture_allocator());
    #[cfg(test)]
    let injected = MAGIC_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || MAGIC_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    if injected || owners.try_reserve_exact(1).is_err() || owners.capacity() != 1 {
        return Err(owner);
    }
    owners.push(owner.take());
    assert_eq!(
        owners.len(),
        1,
        "one MagicRef locus owns one manifest entry"
    );
    assert_eq!(owners.capacity(), 1, "exact MagicRef owner box stays exact");
    Ok(owners.into_boxed_slice().into())
}

fn exact_external_identity_owner_box(
    owner: FragmentExternalIdentityOwner,
) -> Result<FragmentBox<FragmentExternalIdentityOwner>, FragmentExternalIdentityOwner> {
    let mut owners = allocator_api2::vec::Vec::new_in(capture_allocator());
    #[cfg(test)]
    let injected = EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false));
    #[cfg(not(test))]
    let injected = false;
    if injected || owners.try_reserve_exact(1).is_err() || owners.capacity() != 1 {
        return Err(owner);
    }
    owners.push(owner);
    assert_eq!(
        owners.len(),
        1,
        "one external identity locus owns one manifest entry"
    );
    assert_eq!(
        owners.capacity(),
        1,
        "exact external identity owner box stays exact"
    );
    Ok(owners.into_boxed_slice().into())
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
        #[cfg(feature = "perf-normalized-binary-copy")]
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

fn validate_fragment_manifest(
    backing: &FragmentBackingV1,
    manifest: &LocalFragmentManifest,
    vm: &VmIdentityDomain,
) -> Result<(), FragmentBuildRejection> {
    let entry_count = manifest.inner.len();
    let mut seen = Vec::new();
    #[cfg(test)]
    if MANIFEST_JOIN_STORAGE_FAULT.with(|armed| armed.replace(false)) {
        return Err(FragmentBuildRejection::ManifestStorage);
    }
    seen.try_reserve_exact(entry_count)
        .map_err(|_| FragmentBuildRejection::ManifestStorage)?;
    seen.resize(entry_count, false);
    let mut rejection = None;
    backing
        .visit_manifest_projections(|resolved, projection| {
            if rejection.is_some() {
                return Ok(());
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
                    rejection = Some(error);
                }
                return Ok(());
            }
            let (
                lease_id,
                lease_word_offset,
                expected_kind,
                binary_window,
                external_identity_kind,
            ) = match projection {
                FragmentManifestProjection::Binary(FragmentBinaryProjection::Inline { .. }) => {
                    return Ok(());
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
                rejection = Some(FragmentBuildRejection::ManifestLeaseId);
                return Ok(());
            };
            let Some(mark) = seen.get_mut(index) else {
                rejection = Some(FragmentBuildRejection::ManifestLeaseId);
                return Ok(());
            };
            if core::mem::replace(mark, true) {
                rejection = Some(FragmentBuildRejection::ManifestDuplicateLease);
                return Ok(());
            }
            let manifest_id = ManifestLeaseId::from_raw_for_fragment_join(lease_id);
            let Some(entry) = manifest.inner.lease(manifest_id) else {
                rejection = Some(FragmentBuildRejection::ManifestLeaseId);
                return Ok(());
            };
            let carrier = entry.carrier();
            let metadata = entry.metadata();
            if entry.id().get() != lease_id
                || metadata.kind() != expected_kind
                || metadata.owner_generation() != carrier.owner_generation
                || metadata.segment().get() != resolved.segment() - 1
            {
                rejection = Some(FragmentBuildRejection::ManifestMetadata);
                return Ok(());
            }
            if carrier.segment.get() != resolved.segment()
                || carrier.lease_word_offset.get() != lease_word_offset
            {
                rejection = Some(FragmentBuildRejection::ManifestLocus);
                return Ok(());
            }
            match binary_window {
                Some((kind, bit_len, bit_start)) => {
                    let Some(owner) = carrier.owner.binary_owner() else {
                        rejection = Some(FragmentBuildRejection::ManifestMetadata);
                        return Ok(());
                    };
                    if let Err(error) =
                        validate_fragment_binary_window(owner, kind, bit_len, bit_start)
                    {
                        rejection = Some(error);
                    }
                }
                None => {
                    let correct_owner = match expected_kind {
                        ExternalLeaseKind::Resource => carrier.owner.resource_owner().is_some(),
                        ExternalLeaseKind::Magic => {
                            carrier.owner.magic_owner().is_some_and(|owner| {
                                owner
                                    .identity
                                    .internal_domain()
                                    .is_none_or(|source| source.same_vm(vm))
                            })
                        }
                        ExternalLeaseKind::ExternalIdentity => carrier
                            .owner
                            .external_identity_owner()
                            .is_some_and(|owner| {
                                external_identity_kind == Some(owner.kind())
                                    && match owner {
                                        FragmentExternalIdentityOwner::Ref(identity) => identity
                                            .internal_domain()
                                            .is_none(),
                                        FragmentExternalIdentityOwner::Port(identity) => identity
                                            .internal_domain()
                                            .is_none(),
                                        FragmentExternalIdentityOwner::Pid(identity) => identity
                                            .internal_domain()
                                            .is_none(),
                                    }
                            }),
                        ExternalLeaseKind::PersistentMap => carrier
                            .owner
                            .persistent_map_owner()
                            .is_some_and(|owner| owner.belongs_to_vm(vm)),
                        _ => false,
                    };
                    if !correct_owner {
                        rejection = Some(FragmentBuildRejection::ManifestMetadata);
                    }
                }
            }
            Ok(())
        })
        .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
    if let Some(rejection) = rejection {
        return Err(rejection);
    }
    if seen.iter().any(|seen| !seen) {
        return Err(FragmentBuildRejection::ManifestUnusedLease);
    }
    Ok(())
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
            selector: RootId::declared_selector(ordinal),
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
    /// Historical attachment has no nonempty external-owner manifest authority.
    NonEmptyManifestUnsupported,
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
    AccountingPanicked,
}

impl fmt::Display for UniqueFragmentTransferRejection {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NonEmptyManifestUnsupported => formatter
                .write_str("unique Fragment attachment rejects nonempty external-owner manifests"),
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

/// Destination-owned canonical atom resolution for one owned-term install.
#[doc(hidden)]
pub trait OwnedTermAtomResolver {
    /// Destination resolution or admission failure.
    type Error;

    /// Join one canonical atom to the exact destination registry.
    fn resolve(self, atom: Atom) -> Result<AtomIndex, Self::Error>;
}

impl<Resolve, ResolveError> OwnedTermAtomResolver for Resolve
where
    Resolve: FnOnce(Atom) -> Result<AtomIndex, ResolveError>,
{
    type Error = ResolveError;

    fn resolve(self, atom: Atom) -> Result<AtomIndex, Self::Error> {
        self(atom)
    }
}

/// Destination-owned canonical atom resolution for one owned-term cohort.
#[doc(hidden)]
pub trait OwnedTermCohortAtomResolver {
    /// Destination resolution or admission failure.
    type Error;

    /// Join one canonical atom to the exact destination registry.
    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error>;
}

impl<Resolve, ResolveError> OwnedTermCohortAtomResolver for Resolve
where
    Resolve: FnMut(Atom) -> Result<AtomIndex, ResolveError>,
{
    type Error = ResolveError;

    fn resolve(&mut self, atom: Atom) -> Result<AtomIndex, Self::Error> {
        self(atom)
    }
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

    pub(super) fn region_set_detach_manifest(
        &self,
        entries: impl Into<FragmentBox<RegionSetDetachBinaryManifestEntry>>,
    ) -> Result<LocalFragmentManifest, FragmentBuildRejection> {
        let entries = entries.into();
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
            .begin_manifest_in::<FragmentLeaseCarrier>(entries.allocator())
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
                RegionSetDetachManifestOwner::Binary(owner) => (
                    ContainedFragmentLeaseOwner::binary(owner),
                    ExternalLeaseKind::Binary,
                ),
                RegionSetDetachManifestOwner::Resource(owner) => (
                    ContainedFragmentLeaseOwner::resource(owner),
                    ExternalLeaseKind::Resource,
                ),
                RegionSetDetachManifestOwner::Magic(mut owner) => {
                    for carrier in &mut owner {
                        carrier.identity = carrier
                            .identity
                            .retained_in(&self.0.vm)
                            .map_err(|_| FragmentBuildRejection::ManifestStorage)?;
                    }
                    (
                        ContainedFragmentLeaseOwner::magic(owner),
                        ExternalLeaseKind::Magic,
                    )
                }
                RegionSetDetachManifestOwner::ExternalIdentity(mut owner) => {
                    for carrier in &mut owner {
                        *carrier = carrier.clone_exact().retained_in(&self.0.vm)?;
                    }
                    (
                        ContainedFragmentLeaseOwner::external_identity(owner),
                        ExternalLeaseKind::ExternalIdentity,
                    )
                }
                RegionSetDetachManifestOwner::PersistentMap(owner) => (
                    ContainedFragmentLeaseOwner::persistent_map(owner),
                    ExternalLeaseKind::PersistentMap,
                ),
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
        if !manifest.domain().same_domain(&self.0.manifest) {
            manifest.retire();
            return Err(FragmentBuildRejection::ManifestDomainMismatch);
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
        let Some((manifest_requested_bytes, manifest_requested_allocations)) =
            manifest.retained_storage_report()
        else {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        };
        let Some(manifest_retained_binary_bytes) = manifest.retained_binary_charge() else {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        };
        if backing_requested_bytes
            .checked_add(manifest_requested_bytes)
            .is_none()
        {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if backing_requested_allocations
            .checked_add(manifest_requested_allocations)
            .is_none()
        {
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        let (fragment_storage, roots) = backing_parts.into_parts();
        if let Err(rejection) = validate_fragment_manifest(&fragment_storage, &manifest, &self.0.vm)
        {
            manifest.retire();
            return Err(rejection);
        }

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
        if !try_add(
            &self.0.counters.live_manifest_requested_allocations,
            manifest_requested_allocations,
        ) {
            subtract(
                &self.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.0.counters.live_manifest_requested_bytes,
            manifest_requested_bytes,
        ) {
            subtract(
                &self.0.counters.live_manifest_requested_allocations,
                manifest_requested_allocations,
                "Fragment manifest allocation rollback",
            );
            subtract(
                &self.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        if !try_add(
            &self.0.counters.live_manifest_retained_binary_bytes,
            manifest_retained_binary_bytes,
        ) {
            subtract(
                &self.0.counters.live_manifest_requested_bytes,
                manifest_requested_bytes,
                "Fragment manifest byte rollback",
            );
            subtract(
                &self.0.counters.live_manifest_requested_allocations,
                manifest_requested_allocations,
                "Fragment manifest allocation rollback",
            );
            subtract(
                &self.0.counters.live_backing_requested_bytes,
                backing_requested_bytes,
                "Fragment backing byte rollback",
            );
            subtract(
                &self.0.counters.live_backing_requested_allocations,
                backing_requested_allocations,
                "Fragment backing allocation rollback",
            );
            manifest.retire();
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        increment(&self.0.counters.live_registrations, "Fragment registration");
        #[cfg(any(test, feature = "test-observability"))]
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
                module_literal_map_lineage: None,
                detached_module_literal_origins: Box::<[DetachedModuleLiteralOrigin]>::default()
                    .into(),
                activated_module_literal_origin: None,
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
    fn retire(
        &mut self,
        backing_requested_allocations: u64,
        manifest_requested_bytes: u64,
        manifest_requested_allocations: u64,
        manifest_retained_binary_bytes: u64,
    ) {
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
        subtract(
            &counters.live_manifest_requested_bytes,
            manifest_requested_bytes,
            "Fragment manifest byte accounting",
        );
        subtract(
            &counters.live_manifest_requested_allocations,
            manifest_requested_allocations,
            "Fragment manifest allocation accounting",
        );
        subtract(
            &counters.live_manifest_retained_binary_bytes,
            manifest_retained_binary_bytes,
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
    activated_module_literal_origin: Option<ModuleLiteralSourceOrigin>,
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

    pub(super) fn retained_requested_bytes(&self) -> u64 {
        let manifest_requested_bytes = self
            .manifest
            .as_ref()
            .and_then(LocalFragmentManifest::retained_storage_report)
            .map(|report| report.0)
            .expect("registered Fragment manifest accounting remains representable");
        self.registration
            .backing_requested_bytes
            .checked_add(manifest_requested_bytes)
            .expect("registered Fragment total byte accounting was preflighted")
    }

    pub(super) fn retained_requested_allocations(&self) -> u64 {
        let manifest_requested_allocations = self
            .manifest
            .as_ref()
            .and_then(LocalFragmentManifest::retained_storage_report)
            .map(|report| report.1)
            .expect("registered Fragment manifest accounting remains representable");
        self.fragment_storage
            .retained_requested_allocations()
            .checked_add(self.root_group.retained_requested_allocations())
            .and_then(|total| {
                total.checked_add(
                    self.module_literal_map_lineage
                        .as_ref()
                        .map(|lineage| lineage[0].retained_requested_allocations())
                        .unwrap_or(0),
                )
            })
            .and_then(|total| {
                total.checked_add(u64::from(!self.detached_module_literal_origins.is_empty()))
            })
            .and_then(|total| total.checked_add(manifest_requested_allocations))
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

    fn persistent_map_owner(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<Option<&Arc<PersistentMapStore>>, FragmentBuildRejection> {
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
        let owner = carrier
            .owner
            .persistent_map_owner()
            .filter(|owner| owner.belongs_to_vm(self.vm()))
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        Ok(Some(owner))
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
        let backing_requested_allocations = self
            .fragment_storage
            .retained_requested_allocations()
            .checked_add(self.root_group.retained_requested_allocations())
            .and_then(|total| {
                total.checked_add(
                    self.module_literal_map_lineage
                        .as_ref()
                        .map(|lineage| lineage[0].retained_requested_allocations())
                        .unwrap_or(0),
                )
            })
            .and_then(|total| {
                total.checked_add(u64::from(!self.detached_module_literal_origins.is_empty()))
            })
            .expect("registered Fragment backing allocation accounting remains exact");
        let manifest = self
            .manifest
            .as_ref()
            .expect("live Fragment backing owns its manifest");
        let (manifest_requested_bytes, manifest_requested_allocations) = manifest
            .retained_storage_report()
            .expect("registered Fragment manifest accounting remains representable");
        let manifest_retained_binary_bytes = manifest
            .retained_binary_charge()
            .expect("registered Fragment retained binary charge remains representable");
        self.registration.retire(
            backing_requested_allocations,
            manifest_requested_bytes,
            manifest_requested_allocations,
            manifest_retained_binary_bytes,
        );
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
        let Self {
            backing,
            _thread_bound: _,
        } = self;
        if !backing.vm().accepts_fragment_publication() {
            #[cfg(any(test, feature = "test-observability"))]
            increment(
                &backing.domain().0.counters.seal_vm_terminal_rejections,
                "terminal Fragment seal rejection",
            );
            return Err(FragmentBuildRejection::VmTerminal);
        }
        #[cfg(any(test, feature = "test-observability"))]
        increment(&backing.domain().0.counters.seals, "Fragment seal");
        Ok(SealedUniqueFragment { backing })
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

#[derive(Clone)]
pub(super) enum OwnedTermStorage {
    Inline(PortableImmediate),
    FragmentRoot(SharedFragmentRoot),
}

/// Process-independent immutable term authority.
///
/// Portable immediates retain semantic identity without a source VM's packed
/// word. Compound terms retain one opaque root capability into an immutable
/// shared Fragment. Cloning this value clones only the immediate identity or
/// the shared owner capability; final Fragment retirement occurs after the
/// final clone is dropped.
#[doc(hidden)]
#[derive(Clone)]
#[must_use = "an owned term retains its portable value or Fragment root"]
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

/// Allocation-free consuming iteration over one validated owned-term cohort.
#[doc(hidden)]
pub struct OwnedTermCohortIter {
    terms: std::vec::IntoIter<OwnedTerm>,
}

pub(super) enum PreparedOwnedTermStorage {
    Inline(DetachedInlineTerm),
    SharedFragmentRoot(SharedFragmentRoot),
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

pub(super) enum PreparedOwnedTermCohortRole {
    Inline(DetachedInlineTerm),
    SharedRoot(usize),
}

pub(super) struct PreparedSharedOwnedTermCohort {
    fragment: SharedImmutableFragment,
    roots: Box<[ResolvedFragmentRoot]>,
}

/// Ordered owned values prepared for one atomic same-VM resident commit.
#[doc(hidden)]
#[must_use = "a prepared owned-term cohort must install or retire"]
pub struct PreparedOwnedTermCohort {
    roles: Box<[PreparedOwnedTermCohortRole]>,
    shared: Option<PreparedSharedOwnedTermCohort>,
}

/// One role in a destination-resolved multi-backing owned import.
pub(super) enum PreparedOwnedTermImportRole {
    Inline(DetachedInlineTerm),
    SharedRoot { source: usize, root: usize },
}

/// One exact shared backing and all selected roots imported from it.
pub(super) struct PreparedSharedOwnedTermImport {
    fragment: SharedImmutableFragment,
    roots: Box<[ResolvedFragmentRoot]>,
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
    roles: Box<[PreparedOwnedTermImportRole]>,
    shared: Box<[PreparedSharedOwnedTermImport]>,
}

/// Qualified origin of copied activated-literal objects, without callable code ownership.
#[derive(Clone)]
pub(in crate::execution_word) struct ModuleLiteralSourceOrigin {
    qualification: Arc<()>,
    vm: VmIdentityDomain,
    fragment: UniqueFragmentIdentity,
}

impl ModuleLiteralSourceOrigin {
    pub(in crate::execution_word) fn compare_fragment(
        &self,
        fragment: UniqueFragmentIdentity,
    ) -> std::cmp::Ordering {
        self.fragment
            .fragment_generation
            .get()
            .cmp(&fragment.fragment_generation.get())
            .then_with(|| {
                self.fragment
                    .manifest_generation
                    .get()
                    .cmp(&fragment.manifest_generation.get())
            })
    }

    pub(in crate::execution_word) fn compare_origin(&self, other: &Self) -> std::cmp::Ordering {
        self.compare_fragment(other.fragment)
    }

    pub(in crate::execution_word) fn matches_borrowed_literal(
        &self,
        qualification: &Arc<()>,
        vm: &VmIdentityDomain,
        fragment: UniqueFragmentIdentity,
    ) -> bool {
        Arc::ptr_eq(&self.qualification, qualification)
            && self.vm.same_vm(vm)
            && self.fragment == fragment
    }

    pub(in crate::execution_word) fn same_source(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.qualification, &other.qualification)
            && self.vm.same_vm(&other.vm)
            && self.fragment == other.fragment
    }

    pub(in crate::execution_word) fn belongs_to_vm(&self, vm: &VmIdentityDomain) -> bool {
        self.vm.same_vm(vm)
    }
}

/// Inert origin evidence for one object in an immutable detached Fragment.
pub(super) struct DetachedModuleLiteralOrigin {
    pub(super) detached_root: super::FragmentRootLocation,
    pub(super) origin: ModuleLiteralSourceOrigin,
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
    origin: Option<ModuleLiteralSourceOrigin>,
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

impl OwnedTermCohort {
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
        if terms.is_empty() {
            return Err(OwnedTermCohortRejection::Empty);
        }
        if terms.capacity() != terms.len() {
            return Err(OwnedTermCohortRejection::Storage);
        }
        Self::validate_one_backing(&terms)?;
        Ok(Self {
            terms: terms.into_boxed_slice(),
        })
    }

    fn validate_one_backing(terms: &[OwnedTerm]) -> Result<(), OwnedTermCohortRejection> {
        let mut backing = None;
        for term in terms {
            let OwnedTermStorage::FragmentRoot(root) = &term.storage else {
                continue;
            };
            if let Some(expected) = backing {
                if !Arc::ptr_eq(expected, &root.fragment.backing) {
                    return Err(OwnedTermCohortRejection::MultipleFragmentBackings);
                }
            } else {
                backing = Some(&root.fragment.backing);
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
        mut resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermCohort, OwnedTermCohortPreparationRejection<ResolveError>> {
        let owned = self.into_boxed_terms();
        let role_count = owned.len();
        let shared_count = owned
            .iter()
            .filter(|term| matches!(term.storage, OwnedTermStorage::FragmentRoot(_)))
            .count();
        if take_owned_term_cohort_storage_fault(OwnedTermCohortStorageFault::PreparedRoles) {
            return Err(OwnedTermCohortPreparationRejection::Storage);
        }
        let mut roles = Vec::new();
        roles
            .try_reserve_exact(role_count)
            .map_err(|_| OwnedTermCohortPreparationRejection::Storage)?;
        if roles.capacity() != role_count {
            return Err(OwnedTermCohortPreparationRejection::Storage);
        }
        if take_owned_term_cohort_storage_fault(OwnedTermCohortStorageFault::PreparedRoots) {
            return Err(OwnedTermCohortPreparationRejection::Storage);
        }
        let mut shared_roots = Vec::new();
        shared_roots
            .try_reserve_exact(shared_count)
            .map_err(|_| OwnedTermCohortPreparationRejection::Storage)?;
        if shared_count != 0 && shared_roots.capacity() != shared_count {
            return Err(OwnedTermCohortPreparationRejection::Storage);
        }
        let mut shared_fragment: Option<SharedImmutableFragment> = None;

        for term in owned {
            match term.storage {
                OwnedTermStorage::Inline(value) => {
                    let inline = if let Some(small) = value.as_small() {
                        DetachedInlineTerm::Small(small)
                    } else if let Some(atom) = value.as_atom() {
                        let resolved = resolve_atom
                            .resolve(atom.clone())
                            .map_err(OwnedTermCohortPreparationRejection::AtomResolution)?;
                        if resolved.atom() != atom {
                            return Err(OwnedTermCohortPreparationRejection::AtomIdentityMismatch);
                        }
                        ExecutionWord::atom(resolved.index())
                            .map_err(OwnedTermCohortPreparationRejection::AtomIndex)?;
                        DetachedInlineTerm::Atom(resolved)
                    } else {
                        debug_assert!(value.is_nil());
                        DetachedInlineTerm::Nil
                    };
                    roles.push(PreparedOwnedTermCohortRole::Inline(inline));
                }
                OwnedTermStorage::FragmentRoot(root) => {
                    let resolved = root
                        .resolve()
                        .map_err(|_| OwnedTermCohortPreparationRejection::InvalidSharedRoot)?;
                    let SharedFragmentRoot { fragment, root: _ } = root;
                    if let Some(expected) = &shared_fragment {
                        debug_assert!(Arc::ptr_eq(&expected.backing, &fragment.backing));
                        drop(fragment);
                    } else {
                        shared_fragment = Some(fragment);
                    }
                    let selected = shared_roots.len();
                    shared_roots.push(resolved);
                    roles.push(PreparedOwnedTermCohortRole::SharedRoot(selected));
                }
            }
        }

        debug_assert_eq!(roles.len(), role_count);
        debug_assert_eq!(shared_roots.len(), shared_count);
        let roles = roles.into_boxed_slice();
        let shared = shared_fragment.map(|fragment| PreparedSharedOwnedTermCohort {
            fragment,
            roots: shared_roots.into_boxed_slice(),
        });
        Ok(PreparedOwnedTermCohort { roles, shared })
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
        match (&self.storage, &other.storage) {
            (OwnedTermStorage::FragmentRoot(left), OwnedTermStorage::FragmentRoot(right)) => {
                left.same_storage(right)
            }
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
        }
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
        let OwnedTermStorage::FragmentRoot(root) = &self.storage else {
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
            OwnedTermStorage::FragmentRoot(_) => None,
        }
    }

    /// Whether this owned value is the canonical empty-list immediate.
    ///
    /// This observation does not project or traverse a compound Fragment.
    #[must_use]
    pub fn is_portable_nil(&self) -> bool {
        match &self.storage {
            OwnedTermStorage::Inline(value) => value.is_nil(),
            OwnedTermStorage::FragmentRoot(_) => false,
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
            OwnedTermStorage::FragmentRoot(_) => None,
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
        mut resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermImportBatch, OwnedTermImportBatchPreparationRejection<ResolveError>>
    {
        let prepared = Self::prepare_same_vm_process_import_batch_borrowed(&terms, |atom| {
            OwnedTermCohortAtomResolver::resolve(&mut resolve_atom, atom)
        })?;
        drop(terms);
        Ok(prepared)
    }

    pub(super) fn prepare_same_vm_process_import_batch_borrowed<ResolveError>(
        terms: &[Self],
        mut resolve_atom: impl OwnedTermCohortAtomResolver<Error = ResolveError>,
    ) -> Result<PreparedOwnedTermImportBatch, OwnedTermImportBatchPreparationRejection<ResolveError>>
    {
        struct SharedBuilder {
            fragment: SharedImmutableFragment,
            roots: Vec<ResolvedFragmentRoot>,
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
                    } else {
                        debug_assert!(value.is_nil());
                        DetachedInlineTerm::Nil
                    };
                    roles.push(PreparedOwnedTermImportRole::Inline(inline));
                }
                OwnedTermStorage::FragmentRoot(root) => {
                    let resolved = root
                        .resolve()
                        .map_err(|_| OwnedTermImportBatchPreparationRejection::InvalidSharedRoot)?;
                    let fragment = root.fragment.clone();
                    let source = shared.iter().position(|candidate| {
                        Arc::ptr_eq(&candidate.fragment.backing, &fragment.backing)
                    });
                    let source = match source {
                        Some(source) => {
                            drop(fragment);
                            source
                        }
                        None => {
                            shared
                                .try_reserve(1)
                                .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
                            let source = shared.len();
                            shared.push(SharedBuilder {
                                fragment,
                                roots: Vec::new(),
                            });
                            source
                        }
                    };
                    let roots = &mut shared[source].roots;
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
            let root_count = source.roots.len();
            let mut exact_roots = Vec::new();
            exact_roots
                .try_reserve_exact(root_count)
                .map_err(|_| OwnedTermImportBatchPreparationRejection::Storage)?;
            if exact_roots.capacity() != root_count {
                return Err(OwnedTermImportBatchPreparationRejection::Storage);
            }
            exact_roots.extend(source.roots);
            exact_shared.push(PreparedSharedOwnedTermImport {
                fragment: source.fragment,
                roots: exact_roots.into_boxed_slice(),
            });
        }
        Ok(PreparedOwnedTermImportBatch {
            roles: roles.into_boxed_slice(),
            shared: exact_shared.into_boxed_slice(),
        })
    }

    /// Retain one canonical portable small integer.
    ///
    /// # Errors
    ///
    /// Rejects an integer outside the signed i61 immediate range.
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
        resolve_atom: impl OwnedTermAtomResolver<Error = ResolveError>,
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
                } else {
                    debug_assert!(value.is_nil());
                    DetachedInlineTerm::Nil
                };
                PreparedOwnedTermStorage::Inline(inline)
            }
            OwnedTermStorage::FragmentRoot(root) => {
                PreparedOwnedTermStorage::SharedFragmentRoot(root)
            }
        };
        Ok(PreparedOwnedTerm { storage })
    }

    #[cfg(test)]
    fn shares_fragment_backing_with(&self, other: &Self) -> bool {
        match (&self.storage, &other.storage) {
            (OwnedTermStorage::FragmentRoot(left), OwnedTermStorage::FragmentRoot(right)) => {
                left.shares_backing_with(right)
            }
            _ => false,
        }
    }
}

impl PreparedOwnedTerm {
    pub(super) fn into_storage(self) -> PreparedOwnedTermStorage {
        self.storage
    }
}

impl PreparedOwnedTermCohort {
    pub(super) fn into_parts(
        self,
    ) -> (
        Box<[PreparedOwnedTermCohortRole]>,
        Option<PreparedSharedOwnedTermCohort>,
    ) {
        (self.roles, self.shared)
    }
}

impl PreparedOwnedTermImportBatch {
    pub(super) fn into_import_parts(
        self,
    ) -> (
        Box<[PreparedOwnedTermImportRole]>,
        Box<[PreparedSharedOwnedTermImport]>,
    ) {
        (self.roles, self.shared)
    }
}

impl PreparedSharedOwnedTermImport {
    pub(super) fn into_nonmoving_copy_source(self) -> FragmentHeapCopySource {
        FragmentHeapCopySource {
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            roots: FragmentHeapCopyRootSelection::OwnedCohort(self.roots),
        }
    }

    pub(super) fn retire_contained(self) -> bool {
        retire_fragment_heap_copy_owner(FragmentHeapCopyBacking::Shared(self.fragment))
    }

    pub(super) fn root_count(&self) -> usize {
        self.roots.len()
    }

    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        FragmentHeapCopyTerminal::from_owner(FragmentHeapCopyBacking::Shared(self.fragment))
            .reject_clock(rejection)
    }

    pub(super) fn into_import_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        FragmentHeapCopyTransit {
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            destination,
            roots: FragmentHeapCopyRootSelection::OwnedCohort(self.roots),
        }
    }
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
        qualification: Arc<()>,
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
        let origin = ModuleLiteralSourceOrigin {
            qualification,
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

impl PreparedSharedOwnedTermCohort {
    pub(super) fn reject_heap_copy_destination(
        self,
        rejection: TermDomainClockRejection,
    ) -> FragmentHeapCopyClockFailure {
        FragmentHeapCopyTerminal::from_owner(FragmentHeapCopyBacking::Shared(self.fragment))
            .reject_clock(rejection)
    }

    pub(super) fn into_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
    ) -> FragmentHeapCopyTransit {
        FragmentHeapCopyTransit {
            backing: Some(FragmentHeapCopyBacking::Shared(self.fragment)),
            destination,
            roots: FragmentHeapCopyRootSelection::OwnedCohort(self.roots),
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
    /// the canonical signed i61 invariant.
    pub fn into_owned(self) -> Result<OwnedTerm, OwnedTermPublicationRejection> {
        match self.storage {
            DetachedTermStorage::Inline(DetachedInlineTerm::Small(value)) => {
                Ok(OwnedTerm::portable_small(value)
                    .expect("a detached small already satisfies the canonical i61 bound"))
            }
            DetachedTermStorage::Inline(DetachedInlineTerm::Atom(atom)) => {
                Ok(OwnedTerm::portable_atom(atom.atom().clone()))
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

impl SealedUniqueFragment {
    /// Qualify the original immutable literal backing before any Store retains it.
    pub(in crate::execution_word) fn stamp_activated_module_literal_origin(
        mut self,
        qualification: Arc<()>,
        vm: VmIdentityDomain,
    ) -> Result<Self, FragmentBuildRejection> {
        if !self.backing.vm().same_vm(&vm)
            || self.backing.activated_module_literal_origin.is_some()
            || !self.backing.detached_module_literal_origins.is_empty()
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        self.backing.activated_module_literal_origin = Some(ModuleLiteralSourceOrigin {
            qualification,
            vm,
            fragment: self.backing.identity(),
        });
        Ok(self)
    }

    /// Attach preallocated origin evidence before exposing this private owner.
    pub(super) fn install_detached_module_literal_origins(
        &mut self,
        entries: impl Into<FragmentBox<DetachedModuleLiteralOrigin>>,
    ) -> Result<(), FragmentBuildRejection> {
        let entries = entries.into();
        if !self.backing.detached_module_literal_origins.is_empty()
            || self.backing.activated_module_literal_origin.is_some()
        {
            return Err(FragmentBuildRejection::ManifestMetadata);
        }
        for entry in entries.iter() {
            if !entry.origin.belongs_to_vm(self.backing.vm()) {
                return Err(FragmentBuildRejection::ManifestMetadata);
            }
            // The sealed backing already validates each complete object. Origin
            // evidence requires an exact typed start, including non-containers.
            self.backing
                .fragment_storage
                .resolve_location(entry.detached_root)
                .ok_or(FragmentBuildRejection::ManifestLocus)?;
        }
        let requested_bytes = entries
            .len()
            .checked_mul(core::mem::size_of::<DetachedModuleLiteralOrigin>())
            .and_then(|bytes| u64::try_from(bytes).ok())
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let requested_allocations = u64::from(!entries.is_empty());
        let total_bytes = self
            .backing
            .registration
            .backing_requested_bytes
            .checked_add(requested_bytes)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        let manifest = self
            .backing
            .manifest
            .as_ref()
            .ok_or(FragmentBuildRejection::ManifestMetadata)?;
        let (manifest_bytes, _) = manifest
            .retained_storage_report()
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        total_bytes
            .checked_add(manifest_bytes)
            .ok_or(FragmentBuildRejection::AccountingOverflow)?;
        self.backing
            .retained_requested_allocations()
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
                "detached literal origin allocation rollback",
            );
            return Err(FragmentBuildRejection::AccountingOverflow);
        }
        self.backing.registration.backing_requested_bytes = total_bytes;
        self.backing.detached_module_literal_origins = entries;
        Ok(())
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
    /// Sharing and complete root publication are the only two fallible phases.
    /// Either rejection retires the consumed unique backing. Success reuses the
    /// published root batch directly, with no second root container allocation.
    ///
    /// # Errors
    ///
    /// Returns a publication rejection when the unique backing cannot be
    /// shared or its complete exported-root cohort cannot be retained.
    pub fn into_owned_roots(self) -> Result<OwnedTermRootGroup, OwnedTermPublicationRejection> {
        let shared = self
            .into_shared()
            .map_err(OwnedTermPublicationRejection::Share)?;
        let roots = shared
            .publish_roots()
            .map_err(OwnedTermPublicationRejection::Roots)?;
        drop(shared);
        Ok(OwnedTermRootGroup { roots })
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
        let manifest = self
            .backing
            .manifest
            .as_ref()
            .expect("a sealed RegionSet detach owns its joined manifest");
        let (requested_bytes, requested_allocations) = manifest
            .retained_storage_report()
            .expect("a sealed RegionSet detach manifest remains representable");
        let retained_binary_bytes = manifest
            .retained_binary_charge()
            .expect("a sealed RegionSet detach binary charge remains representable");
        (
            requested_bytes,
            requested_allocations,
            retained_binary_bytes,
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
        let Self { backing } = self;
        if !backing.vm().accepts_fragment_publication() {
            #[cfg(any(test, feature = "test-observability"))]
            increment(
                &backing.domain().0.counters.share_vm_terminal_rejections,
                "terminal Fragment share rejection",
            );
            return Err(FragmentShareRejection::VmTerminal);
        }
        #[cfg(any(test, feature = "test-observability"))]
        increment(
            &backing.domain().0.counters.shares,
            "Fragment shared publication",
        );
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
            #[cfg(test)]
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

/// Nonowning identity token for one exact shared Fragment root.
///
/// Semantic plans may retain this token without extending the backing or any
/// external lease lifetime. A purpose-local caller must upgrade and validate
/// the exact backing generation before projecting a value, then drop the
/// returned strong root before ending that bounded read.
pub(super) struct WeakSharedFragmentRoot {
    backing: Weak<SealedFragmentBacking>,
    root: RootId,
    identity: UniqueFragmentIdentity,
}

impl WeakSharedFragmentRoot {
    pub(super) const fn identity(&self) -> UniqueFragmentIdentity {
        self.identity
    }

    pub(super) fn retained_control_blocks(&self) -> usize {
        let _ = (&self.backing, &self.root);
        2
    }

    pub(super) fn matches_semantic_owner(&self, owner: &SharedFragmentRoot) -> bool {
        self.identity == owner.fragment_identity()
            && std::ptr::eq(self.backing.as_ptr(), Arc::as_ptr(&owner.fragment.backing))
    }
}

impl SharedFragmentRoot {
    /// Exact Fragment and manifest generations retained by this root.
    #[must_use]
    pub fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.fragment.identity()
    }

    pub(super) fn downgrade_for_semantic_plan(&self) -> WeakSharedFragmentRoot {
        WeakSharedFragmentRoot {
            backing: Arc::downgrade(&self.fragment.backing),
            root: self.root.clone(),
            identity: self.fragment_identity(),
        }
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

    #[allow(
        dead_code,
        reason = "shared root projection remains private until the 5b scoped facade cut"
    )]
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

    pub(super) fn into_module_literal_heap_copy_transit(
        self,
        destination: FragmentHeapCopyBinding,
        hamt_state: Option<usize>,
        hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>,
    ) -> FragmentHeapCopyTransit {
        let root = self
            .resolve()
            .expect("an activated literal retains one checked public root");
        let Self { fragment, root: _ } = self;
        FragmentHeapCopyTransit {
            backing: Some(FragmentHeapCopyBacking::Shared(fragment)),
            destination,
            roots: FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                roots: Box::new([root]),
                hamt_states: Box::new([hamt_state]),
                hamts,
                origin: None,
            },
        }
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
    ModuleLiteralCohort {
        roots: Box<[ResolvedFragmentRoot]>,
        hamt_states: Box<[Option<usize>]>,
        hamts: Option<Arc<ActivatedModuleLiteralHamtCohort>>,
        origin: Option<ModuleLiteralSourceOrigin>,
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
            FragmentHeapCopyRootSelection::OwnedCohort(roots) => roots.len(),
            FragmentHeapCopyRootSelection::ModuleLiteralCohort { roots, .. } => roots.len(),
        }
    }

    pub(super) fn detached_module_literal_origins(&self) -> &[DetachedModuleLiteralOrigin] {
        &self.backing().detached_module_literal_origins
    }

    pub(in crate::execution_word) fn module_literal_source_origin(
        &self,
    ) -> Option<&ModuleLiteralSourceOrigin> {
        match &self.roots {
            FragmentHeapCopyRootSelection::ModuleLiteralCohort {
                origin: Some(origin),
                ..
            } => Some(origin),
            _ => self.backing().activated_module_literal_origin.as_ref(),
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
            | FragmentHeapCopyRootSelection::OwnedCohort(_) => None,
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
            | FragmentHeapCopyRootSelection::OwnedCohort(_) => None,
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
        if let FragmentHeapCopyRootSelection::OwnedCohort(roots) = &self.roots {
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
        | FragmentHeapCopyAdmissionRejection::SourceVmTerminal => None,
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
mod tests {
    use std::any::Any;
    use std::collections::HashSet;
    use std::panic::{AssertUnwindSafe, catch_unwind};
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
    use std::sync::{Arc, Weak};

    use proptest::prelude::*;

    use super::super::structural_fragment::FragmentNumericProjection;
    use super::super::term_domain::{SchedulerTermLease, TermDomainOwner};
    use super::super::{
        OwnedTermBoundedVisitEvent, OwnedTermBoundedVisitor, OwnedTermVisitCursor,
        OwnedTermVisitCursorProgress,
    };
    use crate::external_manifest::ExternalManifestVmOwner;
    use crate::{
        DecodedFragmentStorageWord, ErasedResource, FragmentBigIntSign, FragmentObjectShape,
        FragmentRootLocation, FragmentRootShape, FragmentStorageSealCandidate, ObjectKind,
        SegmentId, StructuralFragmentSegment, VmIdentityRuntimeOwner, WordCount, WordOffset,
        execution_word_proof,
    };

    use super::*;

    struct FragmentTestResource {
        closed: AtomicBool,
    }

    impl ErasedResource for FragmentTestResource {
        fn is_closed(&self) -> bool {
            self.closed.load(AtomicOrdering::SeqCst)
        }

        fn force_close(&self) {
            self.closed.store(true, AtomicOrdering::SeqCst);
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    fn test_resource() -> ResourceRef {
        ResourceRef::from_erased(
            Arc::new(FragmentTestResource {
                closed: AtomicBool::new(false),
            }),
            "fragment::FragmentTestResource",
        )
    }

    struct HostileFragmentResource {
        drops: Arc<AtomicU64>,
        close_calls: Arc<AtomicU64>,
        payload_drops: Arc<AtomicU64>,
    }

    struct HostileFragmentResourcePanicPayload(Arc<AtomicU64>);

    impl Drop for HostileFragmentResourcePanicPayload {
        fn drop(&mut self) {
            increment(&self.0, "hostile Fragment Resource panic payload drop");
            panic!("hostile Fragment Resource panic payload drop");
        }
    }

    impl ErasedResource for HostileFragmentResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {
            increment(&self.close_calls, "hostile Fragment Resource close");
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl Drop for HostileFragmentResource {
        fn drop(&mut self) {
            increment(&self.drops, "hostile Fragment Resource drop");
            std::panic::panic_any(HostileFragmentResourcePanicPayload(Arc::clone(
                &self.payload_drops,
            )));
        }
    }

    fn hostile_resource(
        drops: Arc<AtomicU64>,
        close_calls: Arc<AtomicU64>,
        payload_drops: Arc<AtomicU64>,
    ) -> ResourceRef {
        ResourceRef::from_erased(
            Arc::new(HostileFragmentResource {
                drops,
                close_calls,
                payload_drops,
            }),
            "fragment::HostileFragmentResource",
        )
    }

    struct CountedFragmentResource(Arc<AtomicU64>);

    impl ErasedResource for CountedFragmentResource {
        fn is_closed(&self) -> bool {
            false
        }

        fn force_close(&self) {}

        fn as_any(&self) -> &dyn Any {
            self
        }
    }

    impl Drop for CountedFragmentResource {
        fn drop(&mut self) {
            increment(&self.0, "counted Fragment Resource drop");
        }
    }

    fn counted_resource(drops: Arc<AtomicU64>) -> ResourceRef {
        ResourceRef::from_erased(
            Arc::new(CountedFragmentResource(drops)),
            "fragment::CountedFragmentResource",
        )
    }

    struct FragmentMagicSaveProbe {
        saves: Arc<AtomicU64>,
    }

    struct HostileFragmentMagic {
        drops: Arc<AtomicU64>,
        panic_payload_drops: Arc<AtomicU64>,
    }

    struct HostileFragmentMagicPanicPayload(Arc<AtomicU64>);

    impl Drop for HostileFragmentMagicPanicPayload {
        fn drop(&mut self) {
            increment(&self.0, "hostile Fragment Magic panic payload drop");
            panic!("hostile Fragment Magic panic payload drop");
        }
    }

    impl Drop for HostileFragmentMagic {
        fn drop(&mut self) {
            increment(&self.drops, "hostile Fragment Magic drop");
            std::panic::panic_any(HostileFragmentMagicPanicPayload(Arc::clone(
                &self.panic_payload_drops,
            )));
        }
    }

    struct CountedFragmentMagic(Arc<AtomicU64>);

    impl Drop for CountedFragmentMagic {
        fn drop(&mut self) {
            increment(&self.0, "counted Fragment Magic drop");
        }
    }

    fn track_fragment_magic_save(
        opaque: &Arc<dyn Any + Send + Sync>,
        _reference: &Ref,
    ) -> Result<(), crate::MagicReferenceSaveError> {
        increment(
            &opaque
                .downcast_ref::<FragmentMagicSaveProbe>()
                .expect("Fragment Magic save probe type")
                .saves,
            "Fragment Magic save",
        );
        Ok(())
    }

    fn nonzero(value: u64) -> NonZeroU64 {
        NonZeroU64::new(value).expect("test value is nonzero")
    }

    struct TestPublicationDomain {
        _runtime_owner: VmIdentityRuntimeOwner,
        _term_owner: TermDomainOwner,
        _lease: SchedulerTermLease,
    }

    impl TestPublicationDomain {
        fn new(vm: VmIdentityDomain) -> Self {
            let runtime_owner = VmIdentityRuntimeOwner::new(vm);
            let (term_owner, lease) = runtime_owner.claim_term_domain_owner().unwrap();
            Self {
                _runtime_owner: runtime_owner,
                _term_owner: term_owner,
                _lease: lease,
            }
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

    fn leased_binary_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
        leased_binary_window_structural_proof(lease_id, 520, 0)
    }

    fn resource_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_resource_lease_id(NonZeroU32::new(lease_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(2).unwrap(),
            words,
            vec![proof.fragment_object_start(offset, FragmentObjectShape::Resource)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn external_identity_structural_proof(
        kind: ObjectKind,
        lease_id: u32,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let shape = match kind {
            ObjectKind::Ref => FragmentObjectShape::Ref,
            ObjectKind::Port => FragmentObjectShape::Port,
            ObjectKind::Pid => FragmentObjectShape::Pid,
            _ => panic!("ordinary External identity kind is closed"),
        };
        let words = vec![
            proof.fragment_header(kind, 2).unwrap(),
            proof.fragment_bigint_limb(
                super::super::structural_fragment::FRAGMENT_EXTERNAL_IDENTITY_MARKER,
            ),
            proof.fragment_bigint_limb(u64::from(lease_id)),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(3).unwrap(),
            words,
            vec![proof.fragment_object_start(offset, shape)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn magic_structural_proof(lease_id: u32) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(2).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof
                    .fragment_magic_lease_id(NonZeroU32::new(lease_id).unwrap())
                    .unwrap(),
            ],
            vec![proof.fragment_object_start(offset, FragmentObjectShape::MagicRef)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn magic_pair_structural_proof(first_id: u32, second_id: u32) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_magic_lease_id(NonZeroU32::new(first_id).unwrap())
                .unwrap(),
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_magic_lease_id(NonZeroU32::new(second_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
        );
        let roots = [0, 2].map(|offset| {
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(offset).unwrap(),
            )
        });
        proof
            .fragment_storage_seal_candidate(vec![segment], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn mixed_binary_magic_structural_proof(
        binary_id: u32,
        magic_id: u32,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(520),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(u64::from(binary_id)),
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_magic_lease_id(NonZeroU32::new(magic_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(7).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Binary,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
        );
        let roots = [0, 5].map(|offset| {
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(offset).unwrap(),
            )
        });
        proof
            .fragment_storage_seal_candidate(vec![segment], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn mixed_binary_resource_magic_structural_proof(
        binary_id: u32,
        resource_id: u32,
        magic_id: u32,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(520),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(u64::from(binary_id)),
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_resource_lease_id(NonZeroU32::new(resource_id).unwrap())
                .unwrap(),
            proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
            proof
                .fragment_magic_lease_id(NonZeroU32::new(magic_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(9).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Binary,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::Resource,
                ),
                proof.fragment_object_start(
                    WordOffset::new(7).unwrap(),
                    FragmentObjectShape::MagicRef,
                ),
            ],
        );
        let roots = [
            (0, FragmentRootShape::Boxed),
            (5, FragmentRootShape::Boxed),
            (7, FragmentRootShape::Boxed),
        ]
        .map(|(offset, shape)| {
            proof.fragment_root_location(shape, segment_id, WordOffset::new(offset).unwrap())
        });
        proof
            .fragment_storage_seal_candidate(vec![segment], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn aliased_magic_structural_proof() -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(2).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::MagicRef, 1).unwrap(),
                proof
                    .fragment_magic_lease_id(NonZeroU32::new(1).unwrap())
                    .unwrap(),
            ],
            vec![proof.fragment_object_start(offset, FragmentObjectShape::MagicRef)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root, root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn resource_pair_structural_proof(
        first_id: u32,
        second_id: u32,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_resource_lease_id(NonZeroU32::new(first_id).unwrap())
                .unwrap(),
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_resource_lease_id(NonZeroU32::new(second_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(4).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Resource,
                ),
                proof.fragment_object_start(
                    WordOffset::new(2).unwrap(),
                    FragmentObjectShape::Resource,
                ),
            ],
        );
        let roots = [0, 2].map(|offset| {
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(offset).unwrap(),
            )
        });
        proof
            .fragment_storage_seal_candidate(vec![segment], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn aliased_resource_structural_proof() -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(2).unwrap(),
            vec![
                proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
                proof
                    .fragment_resource_lease_id(NonZeroU32::new(1).unwrap())
                    .unwrap(),
            ],
            vec![proof.fragment_object_start(offset, FragmentObjectShape::Resource)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root, root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn mixed_binary_resource_structural_proof(
        binary_id: u32,
        resource_id: u32,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(520),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(u64::from(binary_id)),
            proof.fragment_header(ObjectKind::Resource, 1).unwrap(),
            proof
                .fragment_resource_lease_id(NonZeroU32::new(resource_id).unwrap())
                .unwrap(),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(7).unwrap(),
            words,
            vec![
                proof.fragment_object_start(
                    WordOffset::new(0).unwrap(),
                    FragmentObjectShape::Binary,
                ),
                proof.fragment_object_start(
                    WordOffset::new(5).unwrap(),
                    FragmentObjectShape::Resource,
                ),
            ],
        );
        let roots = [0, 5].map(|offset| {
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment_id,
                WordOffset::new(offset).unwrap(),
            )
        });
        proof
            .fragment_storage_seal_candidate(vec![segment], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn leased_binary_window_structural_proof(
        lease_id: u32,
        bit_len: u64,
        bit_start: u64,
    ) -> ValidatedFragmentStorageProof {
        leased_window_structural_proof(
            ObjectKind::Binary,
            FragmentObjectShape::Binary,
            lease_id,
            bit_len,
            bit_start,
        )
    }

    fn leased_window_structural_proof(
        kind: ObjectKind,
        shape: FragmentObjectShape,
        lease_id: u32,
        bit_len: u64,
        bit_start: u64,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let words = vec![
            proof.fragment_header(kind, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(bit_len),
            proof.fragment_bigint_limb(bit_start),
            proof.fragment_bigint_limb(u64::from(lease_id)),
        ];
        let starts = vec![proof.fragment_object_start(offset, shape)];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(5).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn aliased_leased_binary_structural_proof() -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(520),
            proof.fragment_bigint_limb(0),
            proof.fragment_bigint_limb(1),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(5).unwrap(),
            words,
            vec![proof.fragment_object_start(offset, FragmentObjectShape::Binary)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root, root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn inline_binary_structural_proof() -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let offset = WordOffset::new(0).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Binary, 3).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_INLINE),
            proof.fragment_bigint_limb(8),
            proof.fragment_bigint_limb(0xa5_u64 << 56),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(4).unwrap(),
            words,
            vec![proof.fragment_object_start(offset, FragmentObjectShape::Binary)],
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, offset);
        proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn binary_alias_window_structural_proof(
        alias_kind: ObjectKind,
        alias_bit_len: u64,
        alias_bit_start: u64,
        carrier_kind: ObjectKind,
        carrier_bit_len: u64,
        carrier_bit_start: u64,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let segment = SegmentId::new(1).unwrap();
        let alias_shape = match alias_kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("a binary alias fixture requires a binary family"),
        };
        let carrier_shape = match carrier_kind {
            ObjectKind::Binary => FragmentObjectShape::Binary,
            ObjectKind::BitBinary => FragmentObjectShape::BitBinary,
            _ => panic!("a binary carrier fixture requires a binary family"),
        };
        let words = vec![
            proof.fragment_header(alias_kind, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_ALIAS),
            proof.fragment_bigint_limb(alias_bit_len),
            proof.fragment_bigint_limb(alias_bit_start),
            proof.fragment_local(
                super::super::FragmentReferenceKind::Boxed,
                segment,
                WordOffset::new(5).unwrap(),
            ),
            proof.fragment_header(carrier_kind, 4).unwrap(),
            proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
            proof.fragment_bigint_limb(carrier_bit_len),
            proof.fragment_bigint_limb(carrier_bit_start),
            proof.fragment_bigint_limb(1),
        ];
        let structural = proof.structural_fragment_segment(
            segment,
            WordCount::new(10).unwrap(),
            words,
            vec![
                proof.fragment_object_start(WordOffset::new(0).unwrap(), alias_shape),
                proof.fragment_object_start(WordOffset::new(5).unwrap(), carrier_shape),
            ],
        );
        let roots = [0, 5].map(|offset| {
            proof.fragment_root_location(
                FragmentRootShape::Boxed,
                segment,
                WordOffset::new(offset).unwrap(),
            )
        });
        proof
            .fragment_storage_seal_candidate(vec![structural], roots.into())
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    fn leased_binary_pair_structural_proof(
        first_id: u32,
        second_id: u32,
        split_segments: bool,
    ) -> ValidatedFragmentStorageProof {
        let proof = execution_word_proof();
        let object_words = |id| {
            vec![
                proof.fragment_header(ObjectKind::Binary, 4).unwrap(),
                proof.fragment_bigint_limb(super::super::BINARY_WINDOW_LEASED),
                proof.fragment_bigint_limb(520),
                proof.fragment_bigint_limb(0),
                proof.fragment_bigint_limb(u64::from(id)),
            ]
        };
        let (segments, roots) = if split_segments {
            (
                vec![
                    proof.structural_fragment_segment(
                        SegmentId::new(1).unwrap(),
                        WordCount::new(5).unwrap(),
                        object_words(first_id),
                        vec![proof.fragment_object_start(
                            WordOffset::new(0).unwrap(),
                            FragmentObjectShape::Binary,
                        )],
                    ),
                    proof.structural_fragment_segment(
                        SegmentId::new(2).unwrap(),
                        WordCount::new(5).unwrap(),
                        object_words(second_id),
                        vec![proof.fragment_object_start(
                            WordOffset::new(0).unwrap(),
                            FragmentObjectShape::Binary,
                        )],
                    ),
                ],
                vec![
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(0).unwrap(),
                    ),
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        SegmentId::new(2).unwrap(),
                        WordOffset::new(0).unwrap(),
                    ),
                ],
            )
        } else {
            let mut words = object_words(first_id);
            words.extend(object_words(second_id));
            (
                vec![proof.structural_fragment_segment(
                    SegmentId::new(1).unwrap(),
                    WordCount::new(10).unwrap(),
                    words,
                    vec![
                        proof.fragment_object_start(
                            WordOffset::new(0).unwrap(),
                            FragmentObjectShape::Binary,
                        ),
                        proof.fragment_object_start(
                            WordOffset::new(5).unwrap(),
                            FragmentObjectShape::Binary,
                        ),
                    ],
                )],
                vec![
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(0).unwrap(),
                    ),
                    proof.fragment_root_location(
                        FragmentRootShape::Boxed,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(5).unwrap(),
                    ),
                ],
            )
        };
        proof
            .fragment_storage_seal_candidate(segments, roots)
            .seal()
            .unwrap()
            .into_parts()
            .0
    }

    #[test]
    fn joined_binary_chunks_preserve_full_words_and_unaligned_windows() {
        let first = 0x0123_4567_89ab_cdef;
        let second = 0xfedc_ba98_7654_3210;
        let proof = execution_word_proof();
        let words = [
            proof.fragment_bigint_limb(first),
            proof.fragment_bigint_limb(second),
        ];
        let inline = JoinedFragmentBinarySemanticView {
            kind: ObjectKind::Binary,
            bit_len: 128,
            storage: JoinedFragmentBinarySemanticStorage::Inline(&words),
        };
        assert_eq!(inline.chunk_bits(0), Some((first, 64)));
        assert_eq!(inline.chunk_bits(64), Some((second, 64)));
        assert_eq!(inline.chunk_bits(8), Some((0x2345_6789_abcd_effe, 64)));
        assert_eq!(inline.chunk_bits(120), Some((0x1000_0000_0000_0000, 8)));
        assert_eq!(inline.chunk_bits(128), None);

        let data = first
            .to_be_bytes()
            .into_iter()
            .chain(second.to_be_bytes())
            .collect();
        let owner = BinaryOwnerLease::try_from_prepared_bytes(data).unwrap();
        let leased = |bit_start, bit_len| JoinedFragmentBinarySemanticView {
            kind: ObjectKind::BitBinary,
            bit_len,
            storage: JoinedFragmentBinarySemanticStorage::Leased {
                bit_start,
                owner: &owner,
            },
        };
        assert_eq!(leased(0, 128).chunk_bits(0), Some((first, 64)));
        assert_eq!(
            leased(8, 120).chunk_bits(0),
            Some((0x2345_6789_abcd_effe, 64))
        );
        assert_eq!(
            leased(1, 127).chunk_bits(0),
            Some((0x0246_8acf_1357_9bdf, 64))
        );
        assert_eq!(leased(1, 127).chunk_bits(63), Some((second, 64)));
        assert_eq!(
            leased(8, 120).chunk_bits(112),
            Some((0x1000_0000_0000_0000, 8))
        );
        assert_eq!(leased(8, 120).chunk_bits(120), None);
    }

    #[test]
    fn binary_manifest_join_is_bijective_accounted_and_closed_to_5c() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let source = fragment_domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = fragment_domain.begin_manifest().unwrap();
        let id = builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        assert_eq!(id.get().get(), 1);
        drop(source);
        let manifest = builder.seal();
        let report = manifest.retained_storage_report().unwrap();
        assert!(report.0 > 0);
        assert_eq!(report.1, 1);
        let proof = leased_binary_structural_proof(1);
        let backing_requested_bytes = proof.retained_requested_bytes().unwrap();
        let backing_requested_allocations = proof.retained_requested_allocations().unwrap();
        let building = fragment_domain.begin_local(proof, manifest).unwrap();
        assert_eq!(
            building.backing.retained_requested_bytes(),
            backing_requested_bytes.checked_add(report.0).unwrap()
        );
        assert_eq!(
            building.backing.retained_requested_allocations(),
            backing_requested_allocations.checked_add(report.1).unwrap()
        );
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_manifest_requested_bytes, report.0);
        assert_eq!(snapshot.live_manifest_requested_allocations, report.1);
        assert_eq!(snapshot.live_manifest_retained_binary_bytes, 65);
        drop(building.seal().unwrap());
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_manifest_requested_bytes, 0);
        assert_eq!(snapshot.live_manifest_requested_allocations, 0);
        assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
    }

    #[test]
    fn resource_manifest_join_is_bijective_accounted_and_closed_to_5c() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let source = fragment_domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!("Resource owner must capture"));
        let expected = source.owner.get().clone();
        let mut builder = fragment_domain.begin_manifest().unwrap();
        let id = builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(id.get().get(), 1);
        assert!(source.owner.get().ptr_eq(&expected));
        assert_eq!(expected.strong_count(), 3);
        drop(source);
        assert_eq!(expected.strong_count(), 2);
        let manifest = builder.seal();
        let report = manifest.retained_storage_report().unwrap();
        assert_eq!(
            report,
            (
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
                2
            )
        );
        let building = fragment_domain
            .begin_local(resource_structural_proof(1), manifest)
            .unwrap();
        let root = building.backing.root_id(0).unwrap();
        let resolved = building.backing.resolve_root(&root).unwrap();
        let joined = building
            .backing
            .joined_resource_projection(resolved)
            .unwrap();
        assert!(joined.owner.ptr_eq(&expected));
        assert!(!joined.owner.is_closed());
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_manifest_requested_bytes, report.0);
        assert_eq!(snapshot.live_manifest_requested_allocations, 2);
        assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
        assert_eq!(manifest_domain.conservation().acquired.resource, 1);
        drop(building.seal().unwrap());
        assert_eq!(expected.strong_count(), 1);
        drop(expected);
        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_manifest_requested_bytes, 0);
        assert_eq!(snapshot.live_manifest_requested_allocations, 0);
        assert_eq!(manifest_domain.conservation().released.resource, 1);
    }

    #[test]
    fn magic_manifest_join_preserves_full_shell_density_and_5c_closure() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let identity = vm.mint_ref_words(&[7, 8, 9, 10, 11]).unwrap();
        let payload = MagicPayload::new(Arc::new(0x84_u64));
        let source = fragment_domain
            .begin_magic_source(identity.clone(), payload.clone())
            .unwrap_or_else(|_| panic!("MagicRef owner must capture"));
        let mut builder = fragment_domain.begin_manifest().unwrap();
        let id = builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(id.get().get(), 1);
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
                2
            ))
        );
        assert_eq!(manifest.retained_binary_charge(), Some(0));
        let building = fragment_domain
            .begin_local(magic_structural_proof(1), manifest)
            .unwrap();
        let root = building.backing.root_id(0).unwrap();
        let resolved = building.backing.resolve_root(&root).unwrap();
        let joined = building.backing.joined_magic_projection(resolved).unwrap();
        assert_eq!(joined.identity, &identity);
        assert!(joined.payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation().acquired.magic, 1);
        drop(building.seal().unwrap());
        assert_eq!(manifest_domain.conservation().released.magic, 1);
    }

    #[test]
    fn magic_source_and_exact_box_failures_return_the_full_shell() {
        for arm in [
            arm_magic_owner_box_reserve_fault as fn(),
            arm_magic_owner_box_capacity_fault as fn(),
        ] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
            let identity = vm.mint_ref_words(&[1, 2]).unwrap();
            let payload = MagicPayload::new(Arc::new(41_u64));
            let source = domain
                .begin_magic_source(identity.clone(), payload.clone())
                .unwrap_or_else(|_| panic!("MagicRef owner must capture"));
            let mut builder = domain.begin_manifest().unwrap();
            arm();
            assert_eq!(
                builder.acquire_magic(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(1).unwrap(),
                ),
                Err(FragmentManifestAcquireRejection::Storage)
            );
            assert_eq!(source.owner.get().identity, identity);
            assert!(source.owner.get().payload.same_shell(&payload));
            assert_eq!(manifest_domain.conservation().acquired.magic, 0);
            drop(builder);
            drop(source);
        }

        let local_vm = VmIdentityDomain::new();
        let foreign_vm = VmIdentityDomain::new();
        let local_publication = TestPublicationDomain::new(local_vm.clone());
        let foreign_publication = TestPublicationDomain::new(foreign_vm.clone());
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(local_vm);
        let identity = foreign_vm.mint_ref_words(&[12, 13, 14]).unwrap();
        let payload = MagicPayload::new(Arc::new(42_u64));
        let failure = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .err()
            .expect("foreign Internal MagicRef must reject");
        assert_eq!(
            failure.rejection,
            FragmentMagicSourceRejection::ForeignInternal
        );
        let (returned_identity, returned_payload) = failure.into_parts();
        assert_eq!(returned_identity, identity);
        assert!(returned_payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation(), Default::default());
        drop(local_publication);
        drop(foreign_publication);
    }

    #[test]
    fn external_identity_owner_box_faults_preserve_source_and_release_exact_incarnation() {
        use crate::{ExternalNodeLease, NodeIdentityReservation, NodeName};

        for arm in [
            arm_external_identity_owner_box_reserve_fault as fn(),
            arm_external_identity_owner_box_capacity_fault as fn(),
        ] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
            let node = NodeName::parse("fragment-owner-fault@identity.test").unwrap();
            let creation = 61;
            let lease = ExternalNodeLease::acquire(node.clone(), creation);
            let identity = Ref::external_with_lease(
                erly_symbols::Ref::new(
                    erly_symbols::Atom::known(node.as_str()),
                    creation,
                    &[7, 11, 13],
                )
                .unwrap(),
                lease.clone(),
            );
            let source = domain
                .begin_external_ref_source(identity)
                .unwrap_or_else(|_| panic!("ordinary External Ref owner must capture"));
            let mut builder = domain.begin_manifest().unwrap();
            arm();
            assert_eq!(
                builder.acquire_external_identity(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(2).unwrap(),
                ),
                Err(FragmentManifestAcquireRejection::Storage)
            );
            assert_eq!(manifest_domain.conservation().acquired.external_identity, 0);
            drop(builder);
            drop(lease);
            assert!(NodeIdentityReservation::exact(node.clone(), creation).is_err());
            drop(source);
            assert!(NodeIdentityReservation::exact(node, creation).is_ok());
        }

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let local = vm.mint_ref_words(&[17, 19]).unwrap();
        let failure = domain
            .begin_external_ref_source(local.clone())
            .err()
            .expect("Internal identity must not enter the ordinary External family");
        assert_eq!(
            failure.rejection,
            FragmentExternalIdentitySourceRejection::InternalIdentity
        );
        match failure.into_owner() {
            FragmentExternalIdentityOwner::Ref(returned) => assert_eq!(returned, local),
            FragmentExternalIdentityOwner::Port(_) | FragmentExternalIdentityOwner::Pid(_) => {
                panic!("the exact rejected identity kind must return")
            }
        }

        let node = NodeName::parse("fragment-owner-accounting@identity.test").unwrap();
        let creation = 67;
        let lease = ExternalNodeLease::acquire(node.clone(), creation);
        let identity = Ref::external_with_lease(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known(node.as_str()),
                creation,
                &[23, 29, 31],
            )
            .unwrap(),
            lease.clone(),
        );
        let source = domain.begin_external_ref_source(identity).unwrap();
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_external_identity(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            )
            .unwrap();
        let manifest = builder.seal();
        let base = manifest.inner.retained_storage_report().unwrap();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                base.requested_bytes
                    + u64::try_from(core::mem::size_of::<FragmentExternalIdentityOwner>()).unwrap(),
                base.requested_allocations + 1,
            ))
        );
        assert_eq!(manifest_domain.conservation().acquired.external_identity, 1);
        drop((manifest, source, lease));
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.released.external_identity, 1);
        assert_eq!(conservation.outstanding().unwrap().external_identity, 0);
        assert!(NodeIdentityReservation::exact(node, creation).is_ok());
    }

    #[test]
    fn external_identity_manifest_join_rejects_the_wrong_owner_kind() {
        use crate::{ExternalNodeLease, NodeName};

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let node = NodeName::parse("fragment-owner-kind@identity.test").unwrap();
        let creation = 71;
        let lease = ExternalNodeLease::acquire(node.clone(), creation);
        let port = Port::external_with_lease(
            erly_symbols::Port::new(erly_symbols::Atom::known(node.as_str()), 37, creation),
            lease,
        );
        let source = domain.begin_external_port_source(port).unwrap();
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_external_identity(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(
                    external_identity_structural_proof(ObjectKind::Ref, 1),
                    builder.seal(),
                )
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );
    }

    #[test]
    fn magic_manifest_join_revalidates_forged_internal_vm() {
        let local_vm = VmIdentityDomain::new();
        let foreign_vm = VmIdentityDomain::new();
        let local_publication = TestPublicationDomain::new(local_vm.clone());
        let foreign_publication = TestPublicationDomain::new(foreign_vm.clone());
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(local_vm);
        let identity = foreign_vm.mint_ref_words(&[21, 22, 23]).unwrap();
        let payload = MagicPayload::new(Arc::new(43_u64));
        let owner = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(identity, payload))
        {
            Ok(owner) => owner,
            Err(_) => panic!("test MagicRef owner box must allocate exactly"),
        };
        let owner_generation = ExternalOwnerGeneration::new(nonzero(1));
        let mut builder = domain.begin_manifest().unwrap();
        let id = builder
            .inner
            .acquire(
                ManifestLeaseMetadata::new(
                    ExternalLeaseKind::Magic,
                    owner_generation,
                    ManifestSegment::new(0),
                ),
                FragmentLeaseCarrier {
                    owner: ContainedFragmentLeaseOwner::magic(owner),
                    owner_generation,
                    segment: SegmentId::new(1).unwrap(),
                    lease_word_offset: WordOffset::new(1).unwrap(),
                },
            )
            .unwrap();
        assert_eq!(id.get().get(), 1);
        assert!(matches!(
            domain.begin_local(magic_structural_proof(1), builder.seal()),
            Err(FragmentBuildRejection::ManifestMetadata)
        ));
        drop(local_publication);
        drop(foreign_publication);
    }

    #[test]
    fn magic_source_terminal_axes_preserve_shell_and_do_not_publish_manifest_edges() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, fragment_owner, domain) = protocol(vm.clone());
        fragment_owner.close();
        let identity = vm.mint_ref_words(&[31]).unwrap();
        let payload = MagicPayload::new(Arc::new(51_u64));
        let failure = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .err()
            .expect("closed Fragment domain must reject MagicRef source");
        assert_eq!(
            failure.rejection,
            FragmentMagicSourceRejection::DomainClosed
        );
        let (returned, returned_payload) = failure.into_parts();
        assert_eq!(returned, identity);
        assert!(returned_payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation(), Default::default());

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        let identity = vm.mint_ref_words(&[32, 33]).unwrap();
        let payload = MagicPayload::new(Arc::new(52_u64));
        drop(runtime);
        let failure = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .err()
            .expect("terminal VM must reject MagicRef source");
        assert_eq!(failure.rejection, FragmentMagicSourceRejection::VmTerminal);
        let (returned, returned_payload) = failure.into_parts();
        assert_eq!(returned, identity);
        assert!(returned_payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation(), Default::default());

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let identity = vm.mint_ref_words(&[34, 35, 36]).unwrap();
        let payload = MagicPayload::new(Arc::new(53_u64));
        vm.exhaust_fragment_generation_for_test();
        let failure = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .err()
            .expect("exhausted VM cursor must reject MagicRef source");
        assert_eq!(
            failure.rejection,
            FragmentMagicSourceRejection::GenerationExhausted
        );
        let (returned, returned_payload) = failure.into_parts();
        assert_eq!(returned, identity);
        assert!(returned_payload.same_shell(&payload));
        assert_eq!(manifest_domain.conservation(), Default::default());
    }

    #[test]
    fn closed_magic_source_rejection_does_not_burn_vm_generation() {
        let vm = VmIdentityDomain::new();
        let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
        let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm.clone(), manifest_b).unwrap();
        let before = domain_b
            .begin_magic_source(
                vm.mint_ref_words(&[71]).unwrap(),
                MagicPayload::new(Arc::new(71_u64)),
            )
            .unwrap_or_else(|_| panic!("live MagicRef source must capture"));
        fragment_owner_a.close();
        let failure = domain_a
            .begin_magic_source(
                vm.mint_ref_words(&[72]).unwrap(),
                MagicPayload::new(Arc::new(72_u64)),
            )
            .err()
            .expect("closed Fragment domain must reject MagicRef source");
        assert_eq!(
            failure.rejection,
            FragmentMagicSourceRejection::DomainClosed
        );
        let after = domain_b
            .begin_magic_source(
                vm.mint_ref_words(&[73]).unwrap(),
                MagicPayload::new(Arc::new(73_u64)),
            )
            .unwrap_or_else(|_| panic!("later MagicRef source must capture"));
        assert_eq!(
            after.owner_generation.get().get(),
            before.owner_generation.get().get() + 1
        );
    }

    #[test]
    fn magic_manifest_entry_limit_and_bijection_failures_remain_typed() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let source = domain
            .begin_magic_source(
                vm.mint_ref_words(&[81]).unwrap(),
                MagicPayload::new(Arc::new(81_u64)),
            )
            .unwrap_or_else(|_| panic!("MagicRef source must capture"));
        let inner = domain
            .0
            .manifest
            .begin_manifest_with_limit::<FragmentLeaseCarrier>(1)
            .unwrap();
        let mut limited = FragmentManifestBuilder {
            inner,
            domain: domain.clone(),
        };
        limited
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(
            limited.acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(3).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::EntryLimit)
        );
        drop(limited);
        assert_eq!(manifest_domain.conservation().acquired.magic, 1);
        assert_eq!(manifest_domain.conservation().released.magic, 1);

        assert_eq!(
            domain
                .begin_local(
                    magic_structural_proof(1),
                    domain.empty_local_manifest().unwrap()
                )
                .unwrap_err(),
            FragmentBuildRejection::ManifestLeaseId
        );
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(magic_pair_structural_proof(1, 1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestDuplicateLease
        );
        let mut builder = domain.begin_manifest().unwrap();
        for offset in [1, 3] {
            builder
                .acquire_magic(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(offset).unwrap(),
                )
                .unwrap();
        }
        assert_eq!(
            domain
                .begin_local(magic_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestUnusedLease
        );
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(magic_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestLocus
        );
    }

    #[test]
    fn magic_manifest_rejects_forged_metadata_owner_variant_and_domain() {
        for wrong_generation in [true, false] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
            let source = domain
                .begin_magic_source(
                    vm.mint_ref_words(&[111]).unwrap(),
                    MagicPayload::new(Arc::new(111_u64)),
                )
                .unwrap_or_else(|_| panic!("MagicRef source must capture"));
            let source_owner = source.owner.get();
            let owner = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(
                source_owner.identity.clone(),
                source_owner.payload.clone(),
            )) {
                Ok(owner) => owner,
                Err(_) => panic!("test MagicRef owner box must allocate exactly"),
            };
            let carrier = FragmentLeaseCarrier {
                owner: ContainedFragmentLeaseOwner::magic(owner),
                owner_generation: source.owner_generation,
                segment: SegmentId::new(1).unwrap(),
                lease_word_offset: WordOffset::new(1).unwrap(),
            };
            let metadata = ManifestLeaseMetadata::new(
                ExternalLeaseKind::Magic,
                if wrong_generation {
                    ExternalOwnerGeneration::new(
                        NonZeroU64::new(source.owner_generation.get().get() + 1).unwrap(),
                    )
                } else {
                    source.owner_generation
                },
                ManifestSegment::new(if wrong_generation { 0 } else { 1 }),
            );
            let mut builder = domain.begin_manifest().unwrap();
            builder.inner.acquire(metadata, carrier).unwrap();
            assert_eq!(
                domain
                    .begin_local(magic_structural_proof(1), builder.seal())
                    .unwrap_err(),
                FragmentBuildRejection::ManifestMetadata
            );
        }

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let magic = domain
            .begin_magic_source(
                vm.mint_ref_words(&[112]).unwrap(),
                MagicPayload::new(Arc::new(112_u64)),
            )
            .unwrap_or_else(|_| panic!("MagicRef source must capture"));
        let resource = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!("Resource source must capture"));
        let resource_owner =
            match exact_resource_owner_box(ContainedResourceRef::new(resource.owner.get().clone()))
            {
                Ok(owner) => owner,
                Err(_) => panic!("test Resource owner box must allocate exactly"),
            };
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .inner
            .acquire(
                ManifestLeaseMetadata::new(
                    ExternalLeaseKind::Magic,
                    resource.owner_generation,
                    ManifestSegment::new(0),
                ),
                FragmentLeaseCarrier {
                    owner: ContainedFragmentLeaseOwner::resource(resource_owner),
                    owner_generation: resource.owner_generation,
                    segment: SegmentId::new(1).unwrap(),
                    lease_word_offset: WordOffset::new(1).unwrap(),
                },
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(magic_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );

        let magic_owner = magic.owner.get();
        let magic_box = match exact_magic_owner_box(ContainedFragmentMagicOwner::new(
            magic_owner.identity.clone(),
            magic_owner.payload.clone(),
        )) {
            Ok(owner) => owner,
            Err(_) => panic!("test MagicRef owner box must allocate exactly"),
        };
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .inner
            .acquire(
                ManifestLeaseMetadata::new(
                    ExternalLeaseKind::Resource,
                    magic.owner_generation,
                    ManifestSegment::new(0),
                ),
                FragmentLeaseCarrier {
                    owner: ContainedFragmentLeaseOwner::magic(magic_box),
                    owner_generation: magic.owner_generation,
                    segment: SegmentId::new(1).unwrap(),
                    lease_word_offset: WordOffset::new(1).unwrap(),
                },
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(resource_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );

        let other_vm = VmIdentityDomain::new();
        let other_publication = TestPublicationDomain::new(other_vm.clone());
        let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
        let foreign = other_domain
            .begin_magic_source(
                Ref::external(
                    erly_symbols::Ref::new(
                        erly_symbols::Atom::known("peer@foreign-fragment-magic.test"),
                        1,
                        &[1, 2, 3],
                    )
                    .unwrap(),
                ),
                MagicPayload::new(Arc::new(113_u64)),
            )
            .unwrap_or_else(|_| panic!("foreign-domain External MagicRef source must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        assert_eq!(
            builder.acquire_magic(
                &foreign,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::ForeignDomain)
        );
        assert!(
            magic
                .owner
                .get()
                .payload
                .same_shell(&magic.owner.get().payload)
        );
        drop(other_publication);
    }

    #[test]
    fn hostile_magic_sources_and_manifest_entries_retire_independently() {
        let drops = Arc::new(AtomicU64::new(0));
        let panic_payload_drops = Arc::new(AtomicU64::new(0));
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm.clone());
        fragment_owner.close();
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            drop(domain.begin_magic_source(
                vm.mint_ref_words(&[121]).unwrap(),
                MagicPayload::new(Arc::new(HostileFragmentMagic {
                    drops: Arc::clone(&drops),
                    panic_payload_drops: Arc::clone(&panic_payload_drops),
                })),
            ));
        }));
        assert!(outcome.is_ok());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(panic_payload_drops.load(Ordering::Relaxed), 0);

        let hostile_drops = Arc::new(AtomicU64::new(0));
        let hostile_panic_payload_drops = Arc::new(AtomicU64::new(0));
        let later_drops = Arc::new(AtomicU64::new(0));
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let hostile = domain
            .begin_magic_source(
                vm.mint_ref_words(&[122]).unwrap(),
                MagicPayload::new(Arc::new(HostileFragmentMagic {
                    drops: Arc::clone(&hostile_drops),
                    panic_payload_drops: Arc::clone(&hostile_panic_payload_drops),
                })),
            )
            .unwrap_or_else(|_| panic!("hostile MagicRef source must capture"));
        let later = domain
            .begin_magic_source(
                vm.mint_ref_words(&[123]).unwrap(),
                MagicPayload::new(Arc::new(CountedFragmentMagic(Arc::clone(&later_drops)))),
            )
            .unwrap_or_else(|_| panic!("later MagicRef source must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_magic(
                &hostile,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        builder
            .acquire_magic(
                &later,
                SegmentId::new(1).unwrap(),
                WordOffset::new(3).unwrap(),
            )
            .unwrap();
        drop(hostile);
        drop(later);
        let manifest = builder.seal();
        let expected_bytes = manifest
            .inner
            .retained_storage_report()
            .unwrap()
            .requested_bytes
            + u64::try_from(2 * std::mem::size_of::<FragmentMagicOwner>()).unwrap();
        let building = domain
            .begin_local(magic_pair_structural_proof(1, 2), manifest)
            .unwrap();
        assert_eq!(
            domain.lifecycle_snapshot().live_manifest_requested_bytes,
            expected_bytes
        );
        assert_eq!(
            domain
                .lifecycle_snapshot()
                .live_manifest_requested_allocations,
            3
        );
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            drop(building.seal().unwrap());
        }));
        assert!(outcome.is_ok());
        assert_eq!(hostile_drops.load(Ordering::Relaxed), 1);
        assert_eq!(hostile_panic_payload_drops.load(Ordering::Relaxed), 0);
        assert_eq!(later_drops.load(Ordering::Relaxed), 1);
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_manifest_requested_bytes, 0);
        assert_eq!(snapshot.live_manifest_requested_allocations, 0);
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.acquired.magic, 2);
        assert_eq!(conservation.released.magic, 2);
        assert!(conservation.is_fully_released());
    }

    #[test]
    fn external_magic_shell_and_mixed_manifest_keep_exact_family_accounting() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let external_identity = Ref::external(
            erly_symbols::Ref::new(
                erly_symbols::Atom::known("peer@fragment-magic.test"),
                7,
                &[41, (1 << 16) | (1 << 17), 42, 0x43, 0],
            )
            .unwrap(),
        );
        let saves = Arc::new(AtomicU64::new(0));
        let payload = MagicPayload::with_save_hook(
            Arc::new(FragmentMagicSaveProbe {
                saves: Arc::clone(&saves),
            }),
            track_fragment_magic_save,
        );
        let magic = domain
            .begin_magic_source(external_identity.clone(), payload.clone())
            .unwrap_or_else(|_| panic!("External MagicRef source must capture"));
        let binary = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
            .unwrap_or_else(|_| panic!("binary source must capture"));
        for magic_first in [false, true] {
            let mut builder = domain.begin_manifest().unwrap();
            if magic_first {
                assert_eq!(
                    builder
                        .acquire_magic(
                            &magic,
                            SegmentId::new(1).unwrap(),
                            WordOffset::new(6).unwrap(),
                        )
                        .unwrap()
                        .get()
                        .get(),
                    1
                );
                assert_eq!(
                    builder
                        .acquire(
                            &binary,
                            SegmentId::new(1).unwrap(),
                            WordOffset::new(4).unwrap(),
                        )
                        .unwrap()
                        .get()
                        .get(),
                    2
                );
            } else {
                assert_eq!(
                    builder
                        .acquire(
                            &binary,
                            SegmentId::new(1).unwrap(),
                            WordOffset::new(4).unwrap(),
                        )
                        .unwrap()
                        .get()
                        .get(),
                    1
                );
                assert_eq!(
                    builder
                        .acquire_magic(
                            &magic,
                            SegmentId::new(1).unwrap(),
                            WordOffset::new(6).unwrap(),
                        )
                        .unwrap()
                        .get()
                        .get(),
                    2
                );
            }
            let manifest = builder.seal();
            assert_eq!(
                manifest.retained_storage_report(),
                Some((
                    manifest
                        .inner
                        .retained_storage_report()
                        .unwrap()
                        .requested_bytes
                        + u64::try_from(std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
                    2
                ))
            );
            assert_eq!(manifest.retained_binary_charge(), Some(65));
            let proof = mixed_binary_magic_structural_proof(
                if magic_first { 2 } else { 1 },
                if magic_first { 1 } else { 2 },
            );
            let building = domain.begin_local(proof, manifest).unwrap();
            let magic_root = building.backing.root_id(1).unwrap();
            let resolved = building.backing.resolve_root(&magic_root).unwrap();
            let joined = building.backing.joined_magic_projection(resolved).unwrap();
            assert_eq!(joined.identity, &external_identity);
            assert!(!joined.identity.is_internal());
            assert!(joined.payload.same_shell(&payload));
            drop(building.seal().unwrap());
        }
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.acquired.binary, 2);
        assert_eq!(conservation.acquired.magic, 2);
        assert_eq!(conservation.released.binary, 2);
        assert_eq!(conservation.released.magic, 2);
        assert_eq!(saves.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn unified_binary_resource_magic_manifest_preserves_all_three_owner_variants() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let binary = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x61; 65])))
            .unwrap_or_else(|_| panic!("binary source must capture"));
        let resource = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!("Resource source must capture"));
        let resource_alias = resource.owner.get().clone();
        let identity = vm.mint_ref_words(&[91, 92, 93]).unwrap();
        let payload = MagicPayload::new(Arc::new(91_u64));
        let magic = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .unwrap_or_else(|_| panic!("MagicRef source must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_magic(
                &magic,
                SegmentId::new(1).unwrap(),
                WordOffset::new(8).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &binary,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire_resource(
                &resource,
                SegmentId::new(1).unwrap(),
                WordOffset::new(6).unwrap(),
            )
            .unwrap();
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(
                        std::mem::size_of::<ResourceRef>()
                            + std::mem::size_of::<FragmentMagicOwner>()
                    )
                    .unwrap(),
                3
            ))
        );
        assert_eq!(manifest.retained_binary_charge(), Some(65));
        let building = domain
            .begin_local(
                mixed_binary_resource_magic_structural_proof(2, 3, 1),
                manifest,
            )
            .unwrap();
        let resource_root = building.backing.root_id(1).unwrap();
        let resource_joined = building
            .backing
            .joined_resource_projection(building.backing.resolve_root(&resource_root).unwrap())
            .unwrap();
        assert!(resource_joined.owner.ptr_eq(&resource_alias));
        let magic_root = building.backing.root_id(2).unwrap();
        let magic_joined = building
            .backing
            .joined_magic_projection(building.backing.resolve_root(&magic_root).unwrap())
            .unwrap();
        assert_eq!(magic_joined.identity, &identity);
        assert!(magic_joined.payload.same_shell(&payload));
        drop(building.seal().unwrap());
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.acquired.binary, 1);
        assert_eq!(conservation.acquired.resource, 1);
        assert_eq!(conservation.acquired.magic, 1);
        assert_eq!(conservation.released, conservation.acquired);
    }

    #[test]
    fn magic_aliases_share_one_locus_while_distinct_equal_shells_keep_two_entries() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let identity = vm.mint_ref_words(&[101, 102, 103]).unwrap();
        let payload = MagicPayload::new(Arc::new(101_u64));
        let source = domain
            .begin_magic_source(identity.clone(), payload.clone())
            .unwrap_or_else(|_| panic!("MagicRef source must capture"));

        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_magic(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        let building = domain
            .begin_local(aliased_magic_structural_proof(), builder.seal())
            .unwrap();
        assert_eq!(building.backing.root_group.roots.count().get(), 2);
        assert_eq!(manifest_domain.conservation().acquired.magic, 1);
        drop(building.seal().unwrap());

        let mut builder = domain.begin_manifest().unwrap();
        for offset in [1, 3] {
            builder
                .acquire_magic(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(offset).unwrap(),
                )
                .unwrap();
        }
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(2 * std::mem::size_of::<FragmentMagicOwner>()).unwrap(),
                3
            ))
        );
        let building = domain
            .begin_local(magic_pair_structural_proof(1, 2), manifest)
            .unwrap();
        for index in 0..2 {
            let root = building.backing.root_id(index).unwrap();
            let joined = building
                .backing
                .joined_magic_projection(building.backing.resolve_root(&root).unwrap())
                .unwrap();
            assert_eq!(joined.identity, &identity);
            assert!(joined.payload.same_shell(&payload));
        }
        drop(building.seal().unwrap());
        assert_eq!(manifest_domain.conservation().acquired.magic, 3);
        assert_eq!(manifest_domain.conservation().released.magic, 3);
    }

    #[test]
    fn resource_source_failure_returns_only_through_contained_escape() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, fragment_owner, fragment_domain) = protocol(vm);
        fragment_owner.close();
        let resource = test_resource();
        let expected = resource.clone();
        let failure = match fragment_domain.begin_resource_source(resource) {
            Ok(_) => panic!("closed Fragment domain must reject Resource source"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentResourceSourceRejection::DomainClosed
        );
        let returned = failure.into_resource();
        assert!(returned.ptr_eq(&expected));
        assert!(!returned.is_closed());
    }

    #[test]
    fn resource_source_terminal_and_exhausted_failures_return_exact_owner() {
        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        drop(runtime);
        let resource = test_resource();
        let expected = resource.clone();
        let failure = match domain.begin_resource_source(resource) {
            Ok(_) => panic!("terminal VM must reject Resource source"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentResourceSourceRejection::VmTerminal
        );
        let returned = failure.into_resource();
        assert!(returned.ptr_eq(&expected));
        assert_eq!(manifest_domain.conservation(), Default::default());

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        vm.exhaust_fragment_generation_for_test();
        let resource = test_resource();
        let expected = resource.clone();
        let failure = match domain.begin_resource_source(resource) {
            Ok(_) => panic!("exhausted VM cursor must reject Resource source"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentResourceSourceRejection::GenerationExhausted
        );
        let returned = failure.into_resource();
        assert!(returned.ptr_eq(&expected));
        assert_eq!(manifest_domain.conservation(), Default::default());
    }

    #[test]
    fn resource_owner_box_failures_preserve_source_edge_and_manifest() {
        for arm in [
            arm_resource_owner_box_reserve_fault as fn(),
            arm_resource_owner_box_capacity_fault as fn(),
        ] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
            let source = domain
                .begin_resource_source(test_resource())
                .unwrap_or_else(|_| panic!("Resource owner must capture"));
            let expected = source.owner.get().clone();
            assert_eq!(expected.strong_count(), 2);
            let mut builder = domain.begin_manifest().unwrap();
            arm();
            assert_eq!(
                builder.acquire_resource(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(1).unwrap(),
                ),
                Err(FragmentManifestAcquireRejection::Storage)
            );
            assert!(source.owner.get().ptr_eq(&expected));
            assert_eq!(expected.strong_count(), 2);
            assert_eq!(manifest_domain.conservation().acquired.resource, 0);
            drop(builder);
            drop(source);
            assert_eq!(expected.strong_count(), 1);
            assert!(!expected.is_closed());
        }
    }

    #[test]
    fn resource_manifest_entry_limit_returns_contained_carrier() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let expected = source.owner.get().clone();
        let inner = domain
            .0
            .manifest
            .begin_manifest_with_limit::<FragmentLeaseCarrier>(1)
            .unwrap();
        let mut builder = FragmentManifestBuilder {
            inner,
            domain: domain.clone(),
        };
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        let before = expected.strong_count();
        assert_eq!(
            builder.acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(3).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::EntryLimit)
        );
        assert_eq!(expected.strong_count(), before);
        drop(builder);
        assert_eq!(manifest_domain.conservation().acquired.resource, 1);
        assert_eq!(manifest_domain.conservation().released.resource, 1);
    }

    #[test]
    fn resource_manifest_wrong_generation_and_segment_metadata_rejects() {
        for wrong_generation in [true, false] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
            let source = domain
                .begin_resource_source(test_resource())
                .unwrap_or_else(|_| panic!());
            let owner =
                exact_resource_owner_box(ContainedResourceRef::new(source.owner.get().clone()))
                    .unwrap_or_else(|_| panic!());
            let carrier = FragmentLeaseCarrier {
                owner: ContainedFragmentLeaseOwner::resource(owner),
                owner_generation: source.owner_generation,
                segment: SegmentId::new(1).unwrap(),
                lease_word_offset: WordOffset::new(1).unwrap(),
            };
            let metadata = ManifestLeaseMetadata::new(
                ExternalLeaseKind::Resource,
                if wrong_generation {
                    ExternalOwnerGeneration::new(
                        NonZeroU64::new(source.owner_generation.get().get() + 1).unwrap(),
                    )
                } else {
                    source.owner_generation
                },
                ManifestSegment::new(if wrong_generation { 0 } else { 1 }),
            );
            let mut builder = domain.begin_manifest().unwrap();
            builder.inner.acquire(metadata, carrier).unwrap();
            assert_eq!(
                domain
                    .begin_local(resource_structural_proof(1), builder.seal())
                    .unwrap_err(),
                FragmentBuildRejection::ManifestMetadata
            );
        }
    }

    #[test]
    fn closed_resource_source_rejection_does_not_burn_vm_generation() {
        let vm = VmIdentityDomain::new();
        let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner_a, domain_a) = FragmentVmOwner::new(vm.clone(), manifest_a).unwrap();
        let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(vm, manifest_b).unwrap();
        let before = domain_b
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        fragment_owner_a.close();
        let failure = match domain_a.begin_resource_source(test_resource()) {
            Ok(_) => panic!("closed Fragment domain must reject Resource source"),
            Err(failure) => failure,
        };
        assert_eq!(
            failure.rejection,
            FragmentResourceSourceRejection::DomainClosed
        );
        let after = domain_b
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        assert_eq!(
            after.owner_generation.get().get(),
            before.owner_generation.get().get() + 1
        );
    }

    #[test]
    fn resource_manifest_join_rejects_missing_duplicate_unused_locus_and_foreign() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        assert_eq!(
            domain
                .begin_local(
                    resource_structural_proof(1),
                    domain.empty_local_manifest().unwrap()
                )
                .unwrap_err(),
            FragmentBuildRejection::ManifestLeaseId
        );

        let source = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(resource_pair_structural_proof(1, 1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestDuplicateLease
        );

        let mut builder = domain.begin_manifest().unwrap();
        for offset in [1, 3] {
            builder
                .acquire_resource(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(offset).unwrap(),
                )
                .unwrap();
        }
        assert_eq!(
            domain
                .begin_local(resource_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestUnusedLease
        );

        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(2).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(resource_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestLocus
        );

        let other_vm = VmIdentityDomain::new();
        let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
        let foreign = other_domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let mut builder = domain.begin_manifest().unwrap();
        assert_eq!(
            builder.acquire_resource(
                &foreign,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::ForeignDomain)
        );

        let same_vm = VmIdentityDomain::new();
        let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
        let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
        let (_fragment_owner_a, domain_a) =
            FragmentVmOwner::new(same_vm.clone(), manifest_a).unwrap();
        let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(same_vm, manifest_b).unwrap();
        let same_vm_foreign = domain_b
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let before = same_vm_foreign.owner.get().strong_count();
        let mut builder = domain_a.begin_manifest().unwrap();
        assert_eq!(
            builder.acquire_resource(
                &same_vm_foreign,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            ),
            Err(FragmentManifestAcquireRejection::ForeignDomain)
        );
        assert_eq!(same_vm_foreign.owner.get().strong_count(), before);
    }

    #[test]
    fn resource_alias_and_distinct_loci_preserve_identity_generation_and_density() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());
        let expected = source.owner.get().clone();

        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
                2
            ))
        );
        domain
            .begin_local(aliased_resource_structural_proof(), manifest)
            .unwrap()
            .retire();

        let mut builder = domain.begin_manifest().unwrap();
        for offset in [1, 3] {
            builder
                .acquire_resource(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(offset).unwrap(),
                )
                .unwrap();
        }
        let manifest = builder.seal();
        assert_eq!(
            manifest.retained_storage_report(),
            Some((
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes
                    + u64::try_from(2 * std::mem::size_of::<ResourceRef>()).unwrap(),
                3
            ))
        );
        let leases: Vec<_> = manifest.inner.leases().collect();
        assert_ne!(leases[0].id(), leases[1].id());
        assert_eq!(
            leases[0].metadata().owner_generation(),
            leases[1].metadata().owner_generation()
        );
        assert!(
            leases[0]
                .carrier()
                .owner
                .resource_owner()
                .unwrap()
                .ptr_eq(leases[1].carrier().owner.resource_owner().unwrap())
        );
        domain
            .begin_local(resource_pair_structural_proof(1, 2), manifest)
            .unwrap()
            .retire();
        assert!(source.owner.get().ptr_eq(&expected));
    }

    #[test]
    fn closed_resource_stays_closed_through_join() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let resource = test_resource();
        resource.close();
        let source = domain
            .begin_resource_source(resource.clone())
            .unwrap_or_else(|_| panic!());
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        let building = domain
            .begin_local(resource_structural_proof(1), builder.seal())
            .unwrap();
        let root = building.backing.root_id(0).unwrap();
        let joined = building
            .backing
            .joined_resource_projection(building.backing.resolve_root(&root).unwrap())
            .unwrap();
        assert!(joined.owner.ptr_eq(&resource));
        assert!(joined.owner.is_closed());
        building.retire();
    }

    #[test]
    fn mixed_binary_resource_manifest_is_one_bijection_in_both_entry_orders() {
        for resource_first in [false, true] {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
            let binary = domain
                .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x5a; 65])))
                .unwrap_or_else(|_| panic!());
            let resource = domain
                .begin_resource_source(test_resource())
                .unwrap_or_else(|_| panic!());
            let mut builder = domain.begin_manifest().unwrap();
            let (binary_id, resource_id) = if resource_first {
                let resource_id = builder
                    .acquire_resource(
                        &resource,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(6).unwrap(),
                    )
                    .unwrap();
                let binary_id = builder
                    .acquire(
                        &binary,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(4).unwrap(),
                    )
                    .unwrap();
                (binary_id, resource_id)
            } else {
                let binary_id = builder
                    .acquire(
                        &binary,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(4).unwrap(),
                    )
                    .unwrap();
                let resource_id = builder
                    .acquire_resource(
                        &resource,
                        SegmentId::new(1).unwrap(),
                        WordOffset::new(6).unwrap(),
                    )
                    .unwrap();
                (binary_id, resource_id)
            };
            let manifest = builder.seal();
            assert_eq!(
                manifest.retained_storage_report(),
                Some((
                    manifest
                        .inner
                        .retained_storage_report()
                        .unwrap()
                        .requested_bytes
                        + u64::try_from(std::mem::size_of::<ResourceRef>()).unwrap(),
                    2
                ))
            );
            assert_eq!(manifest.retained_binary_charge(), Some(65));
            domain
                .begin_local(
                    mixed_binary_resource_structural_proof(
                        binary_id.get().get(),
                        resource_id.get().get(),
                    ),
                    manifest,
                )
                .unwrap()
                .retire();
        }
    }

    #[test]
    fn resource_shell_rejects_binary_carrier_and_binary_shell_rejects_resource_carrier() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let binary = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!());
        let resource = domain
            .begin_resource_source(test_resource())
            .unwrap_or_else(|_| panic!());

        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &binary,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(resource_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );

        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &resource,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        assert_eq!(
            domain
                .begin_local(leased_binary_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestMetadata
        );
    }

    #[test]
    fn hostile_resource_carriers_retire_all_entries_and_final_shared_owner() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let drops = Arc::new(AtomicU64::new(0));
        let closes = Arc::new(AtomicU64::new(0));
        let payload_drops = Arc::new(AtomicU64::new(0));
        let later_drops = Arc::new(AtomicU64::new(0));
        let first = domain
            .begin_resource_source(hostile_resource(
                Arc::clone(&drops),
                Arc::clone(&closes),
                Arc::clone(&payload_drops),
            ))
            .unwrap_or_else(|_| panic!());
        let second = domain
            .begin_resource_source(counted_resource(Arc::clone(&later_drops)))
            .unwrap_or_else(|_| panic!());
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire_resource(
                &first,
                SegmentId::new(1).unwrap(),
                WordOffset::new(1).unwrap(),
            )
            .unwrap();
        builder
            .acquire_resource(
                &second,
                SegmentId::new(1).unwrap(),
                WordOffset::new(3).unwrap(),
            )
            .unwrap();
        drop(first);
        drop(second);
        let shared = domain
            .begin_local(resource_pair_structural_proof(1, 2), builder.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        assert_eq!(drops.load(Ordering::Relaxed), 0);
        let result = catch_unwind(AssertUnwindSafe(|| drop(shared)));
        assert!(result.is_ok());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(closes.load(Ordering::Relaxed), 0);
        assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
        assert_eq!(later_drops.load(Ordering::Relaxed), 1);
        assert_eq!(manifest_domain.conservation().released.resource, 2);
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_manifest_requested_bytes, 0);
        assert_eq!(snapshot.live_manifest_requested_allocations, 0);
        assert_eq!(snapshot.retirements, 1);
    }

    #[test]
    fn ignored_hostile_resource_source_failure_is_contained() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, fragment_owner, domain) = protocol(vm);
        fragment_owner.close();
        let drops = Arc::new(AtomicU64::new(0));
        let closes = Arc::new(AtomicU64::new(0));
        let payload_drops = Arc::new(AtomicU64::new(0));
        let result = catch_unwind(AssertUnwindSafe(|| {
            drop(domain.begin_resource_source(hostile_resource(
                Arc::clone(&drops),
                Arc::clone(&closes),
                Arc::clone(&payload_drops),
            )));
        }));
        assert!(result.is_ok());
        assert_eq!(drops.load(Ordering::Relaxed), 1);
        assert_eq!(closes.load(Ordering::Relaxed), 0);
        assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn binary_manifest_join_rejects_missing_duplicate_unused_and_foreign_entries() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

        let manifest = domain.empty_local_manifest().unwrap();
        assert_eq!(
            domain
                .begin_local(leased_binary_structural_proof(1), manifest)
                .unwrap_err(),
            FragmentBuildRejection::ManifestLeaseId
        );

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        drop(source);
        assert_eq!(
            domain
                .begin_local(leased_binary_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestUnusedLease
        );

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        assert_eq!(
            domain
                .begin_local(
                    leased_binary_pair_structural_proof(1, 1, false),
                    builder.seal()
                )
                .unwrap_err(),
            FragmentBuildRejection::ManifestDuplicateLease
        );

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        assert_eq!(
            domain
                .begin_local(
                    leased_binary_pair_structural_proof(1, 2, false),
                    builder.seal()
                )
                .unwrap_err(),
            FragmentBuildRejection::ManifestLocus
        );

        let other_vm = VmIdentityDomain::new();
        let (_other_manifest_owner, _, _other_fragment_owner, other_domain) = protocol(other_vm);
        let foreign = other_domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        assert_eq!(
            builder
                .acquire(
                    &foreign,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap()
                )
                .unwrap_err(),
            FragmentManifestAcquireRejection::ForeignDomain
        );

        let same_vm = VmIdentityDomain::new();
        let (_owner_a, manifest_a) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
        let (_owner_b, manifest_b) = ExternalManifestVmOwner::new(same_vm.clone()).unwrap();
        let (_fragment_owner_a, domain_a) =
            FragmentVmOwner::new(same_vm.clone(), manifest_a).unwrap();
        let (_fragment_owner_b, domain_b) = FragmentVmOwner::new(same_vm, manifest_b).unwrap();
        let same_vm_foreign = domain_b
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain_a.begin_manifest().unwrap();
        assert_eq!(
            builder
                .acquire(
                    &same_vm_foreign,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap()
                )
                .unwrap_err(),
            FragmentManifestAcquireRejection::ForeignDomain
        );
    }

    #[test]
    fn binary_source_generation_groups_are_exact_and_invalid_owner_is_returned() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let other = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![1; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(2).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &other,
                SegmentId::new(3).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        let manifest = builder.seal();
        let generations: Vec<_> = manifest
            .inner
            .leases()
            .map(|lease| lease.metadata().owner_generation())
            .collect();
        assert_eq!(generations[0], generations[1]);
        assert_ne!(generations[0], generations[2]);

        let root = Arc::<[u8]>::from(vec![2; 64]);
        let root_id = Arc::as_ptr(&root) as *const () as usize;
        let failure = domain
            .begin_binary_source(BinaryStorage::ordinary(root))
            .err()
            .expect("small ordinary owner must reject");
        assert_eq!(
            failure.rejection,
            FragmentBinarySourceRejection::Owner(
                BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
            )
        );
        assert_eq!(failure.storage.refc_info().id, root_id);

        let failure = domain
            .begin_binary_source(
                BinaryStorage::ordinary(Arc::from(vec![3; 65])).repacked(vec![3; 64]),
            )
            .err()
            .expect("small repacked owner must reject");
        assert_eq!(
            failure.rejection,
            FragmentBinarySourceRejection::Owner(
                BinaryOwnerLeaseRejection::UnforcedInlineSizedOwner
            )
        );

        let after_invalid = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![4; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        assert_eq!(
            after_invalid.owner_generation.get().get(),
            other.owner_generation.get().get() + 1,
            "invalid owner preflight does not consume the VM generation cursor"
        );
    }

    #[test]
    fn binary_source_domain_terminal_and_exhausted_failures_return_exact_storage() {
        fn assert_returned(
            failure: FragmentBinarySourceFailure,
            expected: FragmentBinarySourceRejection,
            expected_id: usize,
        ) {
            assert_eq!(failure.rejection, expected);
            assert_eq!(failure.storage.refc_info().id, expected_id);
            assert_eq!(failure.storage.as_slice(), &[0x6d; 65]);
        }

        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (fragment_owner, domain) = FragmentVmOwner::new(vm, manifest_domain.clone()).unwrap();
        fragment_owner.close();
        let root = Arc::<[u8]>::from(vec![0x6d; 65]);
        let id = Arc::as_ptr(&root) as *const () as usize;
        assert_returned(
            domain
                .begin_binary_source(BinaryStorage::ordinary(root))
                .err()
                .unwrap(),
            FragmentBinarySourceRejection::DomainClosed,
            id,
        );
        assert_eq!(domain.lifecycle_snapshot(), Default::default());
        assert_eq!(manifest_domain.conservation(), Default::default());
        drop(manifest_owner);

        let vm = VmIdentityDomain::new();
        let runtime = VmIdentityRuntimeOwner::new(vm.clone());
        let (manifest_owner, manifest_domain) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, domain) =
            FragmentVmOwner::new(vm.clone(), manifest_domain.clone()).unwrap();
        drop(runtime);
        let root = Arc::<[u8]>::from(vec![0x6d; 65]);
        let id = Arc::as_ptr(&root) as *const () as usize;
        assert_returned(
            domain
                .begin_binary_source(BinaryStorage::ordinary(root))
                .err()
                .unwrap(),
            FragmentBinarySourceRejection::VmTerminal,
            id,
        );
        assert_eq!(domain.lifecycle_snapshot(), Default::default());
        assert_eq!(manifest_domain.conservation(), Default::default());
        drop(manifest_owner);

        let vm = VmIdentityDomain::new();
        let (manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        vm.exhaust_fragment_generation_for_test();
        let root = Arc::<[u8]>::from(vec![0x6d; 65]);
        let id = Arc::as_ptr(&root) as *const () as usize;
        assert_returned(
            domain
                .begin_binary_source(BinaryStorage::ordinary(root))
                .err()
                .unwrap(),
            FragmentBinarySourceRejection::GenerationExhausted,
            id,
        );
        assert_eq!(domain.lifecycle_snapshot(), Default::default());
        assert_eq!(manifest_domain.conservation(), Default::default());
        drop(manifest_owner);
    }

    #[test]
    fn binary_forced_small_windows_and_cross_segment_loci_are_exact() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

        for (storage, bit_len, expected_charge) in [
            (BinaryStorage::writable(256), 0, 256),
            (
                BinaryStorage::writable(64)
                    .continue_writable(0, &[0x5a; 64], 512, 512)
                    .unwrap(),
                512,
                64,
            ),
        ] {
            let source = domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("forced whole small owner must capture"));
            let mut builder = domain.begin_manifest().unwrap();
            builder
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            drop(source);
            let building = domain
                .begin_local(
                    leased_binary_window_structural_proof(1, bit_len, 0),
                    builder.seal(),
                )
                .unwrap();
            assert_eq!(
                domain
                    .lifecycle_snapshot()
                    .live_manifest_retained_binary_bytes,
                expected_charge
            );
            building.retire();
        }

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(2).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let building = domain
            .begin_local(
                leased_binary_pair_structural_proof(1, 2, true),
                builder.seal(),
            )
            .unwrap();
        assert_eq!(
            domain
                .lifecycle_snapshot()
                .live_manifest_retained_binary_bytes,
            130
        );
        building.retire();

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let manifest = builder.seal();
        let report = manifest.retained_storage_report().unwrap();
        assert_eq!(
            report,
            (
                manifest
                    .inner
                    .retained_storage_report()
                    .unwrap()
                    .requested_bytes,
                1
            )
        );
        let building = domain
            .begin_local(aliased_leased_binary_structural_proof(), manifest)
            .unwrap();
        assert_eq!(
            domain
                .lifecycle_snapshot()
                .live_manifest_retained_binary_bytes,
            65
        );
        building.retire();
    }

    #[test]
    fn binary_alias_manifest_join_uses_carrier_owner_extent_and_erases_representation() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

        let storage =
            BinaryStorage::ordinary(Arc::from((0_u8..65).collect::<Vec<_>>().into_boxed_slice()));
        let source = domain
            .begin_binary_source(storage)
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        drop(source);
        let building = domain
            .begin_local(
                binary_alias_window_structural_proof(
                    ObjectKind::BitBinary,
                    513,
                    7,
                    ObjectKind::Binary,
                    520,
                    0,
                ),
                builder.seal(),
            )
            .unwrap();
        {
            let alias = building
                .backing
                .resolve_root(&building.backing.root_id(0).unwrap())
                .unwrap();
            let carrier = building
                .backing
                .resolve_root(&building.backing.root_id(1).unwrap())
                .unwrap();
            let alias = building.backing.joined_binary_semantic_view(alias).unwrap();
            let carrier = building
                .backing
                .joined_binary_semantic_view(carrier)
                .unwrap();
            assert_eq!(alias.kind(), ObjectKind::BitBinary);
            assert_eq!(alias.bit_len(), 513);
            assert_eq!(carrier.kind(), ObjectKind::Binary);
            assert_eq!(carrier.bit_len(), 520);
            assert_ne!(alias.chunk_bits(0), carrier.chunk_bits(0));
        }
        building.retire();

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(9).unwrap(),
            )
            .unwrap();
        drop(source);
        domain
            .begin_local(
                binary_alias_window_structural_proof(
                    ObjectKind::Binary,
                    520,
                    0,
                    ObjectKind::BitBinary,
                    513,
                    7,
                ),
                builder.seal(),
            )
            .unwrap()
            .retire();

        for (storage, alias_bit_len, alias_bit_start) in [
            (BinaryStorage::ordinary(Arc::from(vec![0; 65])), 513, 8),
            (
                BinaryStorage::writable(3)
                    .continue_writable(0, &[0; 3], 24, 24)
                    .unwrap(),
                16,
                0,
            ),
        ] {
            let source = domain
                .begin_binary_source(storage)
                .unwrap_or_else(|_| panic!("alias owner must capture"));
            let mut builder = domain.begin_manifest().unwrap();
            builder
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(9).unwrap(),
                )
                .unwrap();
            drop(source);
            let carrier_bit_len = if alias_bit_len == 16 { 24 } else { 513 };
            let carrier_bit_start = if alias_bit_len == 16 { 0 } else { 7 };
            assert_eq!(
                domain
                    .begin_local(
                        binary_alias_window_structural_proof(
                            if alias_bit_len == 16 {
                                ObjectKind::Binary
                            } else {
                                ObjectKind::BitBinary
                            },
                            alias_bit_len,
                            alias_bit_start,
                            if alias_bit_len == 16 {
                                ObjectKind::Binary
                            } else {
                                ObjectKind::BitBinary
                            },
                            carrier_bit_len,
                            carrier_bit_start,
                        ),
                        builder.seal(),
                    )
                    .unwrap_err(),
                FragmentBuildRejection::BinaryManifestWindow
            );
        }
    }

    #[test]
    fn copied_iovec_manifest_preserves_small_windows_and_checks_extent() {
        for (bytes, bit_start, bit_len, accepted) in
            [(332, 0, 31 * 8, true), (3, 8, 16, true), (3, 8, 24, false)]
        {
            let vm = VmIdentityDomain::new();
            let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
            let owner = BinaryOwnerLease::try_from_iovec_copied_bytes(vec![0x5a; bytes])
                .expect("the actual copied arena admits one retained owner");
            assert_eq!(owner.retained_byte_charge(), bytes);
            let source = FragmentBinarySourceGroup {
                owner: ContainedFragmentLeaseOwner::binary(owner),
                owner_generation: vm.mint_fragment_external_owner_generation().unwrap(),
                domain: Arc::downgrade(&domain.0),
            };
            let mut manifest = domain.begin_manifest().unwrap();
            manifest
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            drop(source);
            let result = domain.begin_local(
                leased_binary_window_structural_proof(1, bit_len, bit_start),
                manifest.seal(),
            );
            if accepted {
                result.unwrap().retire();
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    FragmentBuildRejection::BinaryManifestWindow
                );
            }
        }
    }

    #[test]
    fn native_small_and_bitbinary_manifest_windows_follow_exact_owner_extent() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);

        let source = domain
            .begin_binary_source(native_binary_storage(vec![0xa5; 3]))
            .unwrap_or_else(|_| panic!("whole small native owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        domain
            .begin_local(
                leased_binary_window_structural_proof(1, 24, 0),
                builder.seal(),
            )
            .unwrap()
            .retire();

        for (bit_len, bit_start) in [(16, 0), (16, 8)] {
            let source = domain
                .begin_binary_source(native_binary_storage(vec![0xa5; 3]))
                .unwrap_or_else(|_| panic!("native owner capture is valid"));
            let mut builder = domain.begin_manifest().unwrap();
            builder
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            drop(source);
            assert_eq!(
                domain
                    .begin_local(
                        leased_binary_window_structural_proof(1, bit_len, bit_start),
                        builder.seal(),
                    )
                    .unwrap_err(),
                FragmentBuildRejection::BinaryManifestWindow
            );
        }

        for (bit_len, bit_start, accepted) in [(513, 1, true), (513, 9, false)] {
            let source = domain
                .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0x7c; 65])))
                .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
            let mut builder = domain.begin_manifest().unwrap();
            builder
                .acquire(
                    &source,
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(4).unwrap(),
                )
                .unwrap();
            drop(source);
            let result = domain.begin_local(
                leased_window_structural_proof(
                    ObjectKind::BitBinary,
                    FragmentObjectShape::BitBinary,
                    1,
                    bit_len,
                    bit_start,
                ),
                builder.seal(),
            );
            if accepted {
                result.unwrap().retire();
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    FragmentBuildRejection::BinaryManifestWindow
                );
            }
        }
    }

    #[test]
    fn manifest_join_storage_failure_retires_every_unregistered_owner() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        arm_manifest_join_storage_fault();
        assert_eq!(
            domain
                .begin_local(leased_binary_structural_proof(1), builder.seal())
                .unwrap_err(),
            FragmentBuildRejection::ManifestStorage
        );
        assert_eq!(domain.lifecycle_snapshot(), Default::default());
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.acquired.binary, 1);
        assert_eq!(conservation.released.binary, 1);

        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        drop(builder);
        let conservation = manifest_domain.conservation();
        assert_eq!(conservation.acquired.binary, 2);
        assert_eq!(conservation.released.binary, 2);
    }

    #[test]
    fn shared_binary_manifest_releases_only_with_the_final_backing_owner() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let shared = domain
            .begin_local(aliased_leased_binary_structural_proof(), builder.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let roots = shared.publish_roots().unwrap();
        let root = roots.get(0).unwrap().clone();
        assert_eq!(manifest_domain.conservation().released.binary, 0);
        drop(roots);
        drop(shared);
        assert_eq!(manifest_domain.conservation().released.binary, 0);
        assert_eq!(domain.lifecycle_snapshot().live_registrations, 1);
        drop(root);
        assert_eq!(manifest_domain.conservation().released.binary, 1);
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_manifest_requested_bytes, 0);
        assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
        assert_eq!(snapshot.retirements, 1);
    }

    #[test]
    fn retained_binary_visit_charges_one_leaf_before_yielding() {
        #[derive(Default)]
        struct Capture {
            leaves: usize,
        }
        impl OwnedTermBoundedVisitor for Capture {
            type Error = core::convert::Infallible;
            fn visit(&mut self, _: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
                panic!("captured binary must not emit ordinary binary events")
            }
            fn wants_retained_binary(&self) -> bool {
                true
            }
            fn wants_retained_binary_with_source_geometry(
                &self,
                byte_aligned: bool,
                bit_len: u64,
            ) -> bool {
                assert!(byte_aligned);
                assert_eq!(bit_len, 8);
                self.wants_retained_binary()
            }
            fn retain_binary(
                &mut self,
                range: crate::RetainedBinaryRange,
            ) -> Result<bool, Self::Error> {
                assert_eq!(range.bit_len(), 8);
                self.leaves += 1;
                Ok(true)
            }
        }
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_local(
                inline_binary_structural_proof(),
                domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let mut cursor = OwnedTermVisitCursor::new(source);
        cursor.reserve_work_capacity(2).unwrap();
        let mut capture = Capture::default();
        assert_eq!(
            cursor.resume(&mut capture, 1).unwrap(),
            OwnedTermVisitCursorProgress::Pending { work_charged: 1 }
        );
        assert_eq!(capture.leaves, 1);
        assert_eq!(
            cursor.resume(&mut capture, 1).unwrap(),
            OwnedTermVisitCursorProgress::Ready { work_charged: 0 }
        );
        assert_eq!(capture.leaves, 1);
    }

    #[test]
    fn diagnostic_visit_omits_inline_binary_and_repeats_shared_lease_occurrences() {
        #[derive(Default)]
        struct Observer {
            binaries: Vec<Option<BinaryRefcInfo>>,
            events: usize,
        }

        impl OwnedTermBoundedVisitor for Observer {
            type Error = core::convert::Infallible;

            fn visit(&mut self, event: OwnedTermBoundedVisitEvent) -> Result<(), Self::Error> {
                self.events += 1;
                if let OwnedTermBoundedVisitEvent::BeginBinary { refc_info, .. } = event {
                    self.binaries.push(refc_info);
                }
                Ok(())
            }
        }

        fn observe(source: OwnedTerm) -> Observer {
            let mut cursor = OwnedTermVisitCursor::new_for_diagnostic_observation(source);
            let mut observer = Observer::default();
            loop {
                match cursor.resume(&mut observer, 1).unwrap() {
                    OwnedTermVisitCursorProgress::Pending { .. } => {}
                    OwnedTermVisitCursorProgress::NeedCapacity { required, .. } => {
                        cursor.reserve_work_capacity(required).unwrap();
                    }
                    OwnedTermVisitCursorProgress::Ready { .. } => break,
                }
            }
            drop(cursor);
            observer
        }

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm);
        let inline = domain
            .begin_local(
                inline_binary_structural_proof(),
                domain.empty_local_manifest().unwrap(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms()
            .next()
            .unwrap();
        let inline = observe(inline);
        assert_eq!(inline.binaries, [None]);
        assert_eq!(inline.events, 2);

        let bytes: Arc<[u8]> = Arc::from(vec![0x5a; 65]);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::clone(&bytes)))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let mut occurrences = domain
            .begin_local(aliased_leased_binary_structural_proof(), builder.seal())
            .unwrap()
            .seal()
            .unwrap()
            .into_owned_roots()
            .unwrap()
            .into_terms();
        let first = observe(occurrences.next().unwrap());
        let second = observe(occurrences.next().unwrap());
        assert!(occurrences.next().is_none());
        assert_eq!(first.events, 2, "binary bytes are not diagnostic events");
        assert_eq!(second.events, 2, "shared bytes are not replayed");
        let [Some(first)] = first.binaries.as_slice() else {
            panic!("the first retained occurrence must expose one descriptor")
        };
        let [Some(second)] = second.binaries.as_slice() else {
            panic!("the shared occurrence must expose one descriptor")
        };
        assert_eq!(first.id, second.id);
        assert_eq!(first.size, 65);
        assert_eq!(first.refcount, second.refcount);
        assert_eq!(first.id, Arc::as_ptr(&bytes) as *const () as usize);
    }

    #[test]
    fn terminal_binary_share_rejection_releases_the_carrier_once() {
        let vm = VmIdentityDomain::new();
        let runtime_owner = VmIdentityRuntimeOwner::new(vm.clone());
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let sealed = domain
            .begin_local(leased_binary_structural_proof(1), builder.seal())
            .unwrap()
            .seal()
            .unwrap();
        drop(runtime_owner);
        assert_eq!(
            sealed.into_shared().unwrap_err(),
            FragmentShareRejection::VmTerminal
        );
        assert_eq!(manifest_domain.conservation().released.binary, 1);
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.share_vm_terminal_rejections, 1);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.retirements, 1);
    }

    #[test]
    fn shared_binary_final_drop_contains_hostile_carrier_panic_and_finishes_retirement() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, domain) = protocol(vm);
        let source = domain
            .begin_binary_source(BinaryStorage::ordinary(Arc::from(vec![0; 65])))
            .unwrap_or_else(|_| panic!("large ordinary owner must capture"));
        let mut builder = domain.begin_manifest().unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(1).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        builder
            .acquire(
                &source,
                SegmentId::new(2).unwrap(),
                WordOffset::new(4).unwrap(),
            )
            .unwrap();
        drop(source);
        let shared = domain
            .begin_local(
                leased_binary_pair_structural_proof(1, 2, true),
                builder.seal(),
            )
            .unwrap()
            .seal()
            .unwrap()
            .into_shared()
            .unwrap();
        let payload_drops = Arc::new(AtomicU64::new(0));
        arm_contained_binary_owner_drop_fault(Arc::clone(&payload_drops));
        drop(shared);
        assert_eq!(payload_drops.load(Ordering::Relaxed), 0);
        assert_eq!(manifest_domain.conservation().released.binary, 2);
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_manifest_retained_binary_bytes, 0);
        assert_eq!(snapshot.retirements, 1);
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

    fn aliased_multi_root_structural_proof() -> (
        ValidatedFragmentStorageProof,
        StructuralFragmentSealReport,
        Weak<()>,
    ) {
        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let tuple_offset = WordOffset::new(0).unwrap();
        let cons_offset = WordOffset::new(2).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 1).unwrap(),
            proof.fragment_local(
                super::super::FragmentReferenceKind::Cons,
                segment_id,
                cons_offset,
            ),
            proof.fragment_small(29).unwrap(),
            proof.fragment_nil(),
        ];
        let starts = vec![
            proof.fragment_object_start(tuple_offset, FragmentObjectShape::Tuple),
            proof.fragment_object_start(cons_offset, FragmentObjectShape::Cons),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(4).unwrap(),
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

    struct TestBinaryNativeAllocation {
        bytes: Box<[u8]>,
        reference: crate::Ref,
    }

    impl crate::NativeResourceAllocationManifest for TestBinaryNativeAllocation {
        fn reference(&self) -> &crate::Ref {
            &self.reference
        }

        fn value_type_id(&self) -> std::any::TypeId {
            std::any::TypeId::of::<Self>()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    fn native_binary_storage(bytes: Vec<u8>) -> BinaryStorage {
        let allocation = crate::NativeResourceAllocationLease::from_manifest(Arc::new(
            TestBinaryNativeAllocation {
                bytes: bytes.into_boxed_slice(),
                reference: crate::Ref::external(
                    erly_symbols::Ref::new(
                        erly_symbols::Atom::known("nonode@nohost"),
                        0,
                        &[91, 0, 0],
                    )
                    .unwrap(),
                ),
            },
        ));
        let lease = crate::NativeResourceBinaryLease::from_selector(allocation, |manifest| {
            &manifest
                .as_any()
                .downcast_ref::<TestBinaryNativeAllocation>()
                .unwrap()
                .bytes
        });
        BinaryStorage::native_resource(lease)
    }

    fn sealed(domain: &FragmentVmDomain) -> (SealedUniqueFragment, Weak<()>) {
        let (proof, _report, weak) = structural_proof();
        let manifest = domain.empty_local_manifest().unwrap();
        let building = domain.begin_local(proof, manifest).unwrap();
        (building.seal().unwrap(), weak)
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
        assert_eq!(sealed.backing.retained_requested_bytes(), expected_bytes);
        assert_eq!(
            sealed.backing.retained_requested_allocations(),
            expected_allocations
        );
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
        first_root.selector = RootId::declared_selector(NonZeroU32::new(u32::MAX).unwrap());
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
        other_root.selector = RootId::declared_selector(NonZeroU32::new(u32::MAX).unwrap());
        assert_eq!(
            first.backing.resolve_root(&other_root),
            Err(RootResolutionRejection::DomainMismatch)
        );

        let mut forged_ordinal = first.backing.root_group.root_id(0).unwrap();
        forged_ordinal.selector = RootId::declared_selector(NonZeroU32::new(2).unwrap());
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

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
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

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.seals, 1);
        assert_eq!(snapshot.retirements, 0);
        assert_eq!(snapshot.live_registrations, 1);
        sealed.retire();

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
        assert_eq!(boxed.root.declared_ordinal().unwrap().get(), 1);
        assert_eq!(boxed.resolve().unwrap().compact_coordinate().unwrap(), 0);
        assert_eq!(boxed.resolve().unwrap().shape(), FragmentObjectShape::Tuple);
        let cons = roots.get(1).unwrap();
        assert_eq!(cons.fragment_identity(), identity);
        assert!(Arc::ptr_eq(&cons.fragment.backing, &shared.backing));
        assert!(Weak::ptr_eq(
            &cons.root.domain,
            &shared.backing.root_group.domain
        ));
        assert_eq!(cons.root.declared_ordinal().unwrap().get(), 2);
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
    fn owned_term_preserves_portable_atom_identity_and_one_shared_root_cohort() {
        fn assert_owned<T: Clone + Send + Sync>() {}
        assert_owned::<OwnedTerm>();

        let canonical = erly_symbols::Atom::from_utf8(b"owned_atom").unwrap();
        let source = AtomIndex::pack(canonical.clone(), 7, 3);
        let destination = AtomIndex::pack(canonical.clone(), 91, 8);
        assert_ne!(source.index(), destination.index());
        let portable = OwnedTerm::portable_atom(source.atom().clone());
        let OwnedTermStorage::Inline(stored) = &portable.storage else {
            panic!("a portable atom is not a Fragment or packed VM index")
        };
        assert_eq!(stored.as_atom(), Some(destination.atom()));

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, report, weak) = aliased_multi_root_structural_proof();
        assert_eq!(report.root_count, 2);
        let sealed = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        let before = fragment_domain.lifecycle_snapshot();
        let cohort = sealed.into_owned_roots().unwrap();
        assert_eq!(cohort.len(), 2);
        let mut roots = cohort.into_terms();
        let first = roots.next().unwrap();
        let second = roots.next().unwrap();
        assert!(roots.next().is_none());
        assert!(first.shares_fragment_backing_with(&second));
        let (OwnedTermStorage::FragmentRoot(tuple_root), OwnedTermStorage::FragmentRoot(cons_root)) =
            (&first.storage, &second.storage)
        else {
            panic!("the complete compound cohort must retain both Fragment roots")
        };
        let (backing, tuple) = tuple_root.projection().unwrap();
        let fields = backing.object_fields(tuple).unwrap();
        let [field] = fields else {
            panic!("the owned tuple must retain one field")
        };
        let DecodedFragmentStorageWord::Local(reference) = field.decode().unwrap() else {
            panic!("the owned tuple field must retain its local cons edge")
        };
        assert_eq!(
            backing.resolve_reference(reference).unwrap(),
            cons_root.resolve().unwrap()
        );
        let first_clone = first.clone();
        drop(first);
        drop(second);
        assert!(weak.upgrade().is_some());
        assert_eq!(
            fragment_domain.lifecycle_snapshot().retirements,
            before.retirements
        );
        drop(first_clone);
        assert!(weak.upgrade().is_none());
        let after = fragment_domain.lifecycle_snapshot();
        assert_eq!(after.retirements, before.retirements + 1);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn owned_term_role_selection_keeps_exact_source_and_same_backing_children() {
        use crate::OwnedTermRolePath;

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let (proof, _report, weak) = aliased_multi_root_structural_proof();
        let sealed = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        let cohort = sealed.into_owned_roots().unwrap();
        let mut roots = cohort.into_terms();
        let source = roots.next().unwrap();
        let declared_child = roots.next().unwrap();
        drop(roots);

        let selection = source
            .select_same_backing_roles(
                vec![
                    OwnedTermRolePath::root(),
                    OwnedTermRolePath::root().tuple_field(0).unwrap(),
                ]
                .into_boxed_slice(),
            )
            .unwrap();
        assert_eq!(selection.len(), 2);
        let mut roles = selection.into_roles().into_iter();
        let returned_source = roles.next().unwrap();
        let selected_child = roles.next().unwrap();
        assert!(roles.next().is_none());
        assert!(returned_source.shares_fragment_backing_with(&selected_child));
        let OwnedTermStorage::FragmentRoot(selected_root) = &selected_child.storage else {
            panic!("a compound child must retain one same-backing root")
        };
        assert_eq!(
            selected_root.resolve().unwrap(),
            match &declared_child.storage {
                OwnedTermStorage::FragmentRoot(root) => root.resolve().unwrap(),
                OwnedTermStorage::Inline(_) => panic!("the declared child is compound"),
            }
        );

        let expected_owner = returned_source.clone();
        let failure = returned_source
            .select_same_backing_roles(
                vec![OwnedTermRolePath::root().tuple_field(9).unwrap()].into_boxed_slice(),
            )
            .unwrap_err();
        assert_eq!(
            failure.rejection,
            crate::OwnedTermRoleSelectionRejection::InvalidPath
        );
        assert_eq!(failure.paths.len(), 1);
        assert!(failure.source.shares_fragment_backing_with(&expected_owner));
        let (
            OwnedTermStorage::FragmentRoot(recovered),
            OwnedTermStorage::FragmentRoot(expected_root),
        ) = (&failure.source.storage, &expected_owner.storage)
        else {
            panic!("the rejected source remains compound")
        };
        assert!(recovered.same_storage(expected_root));

        drop(failure);
        drop(expected_owner);
        drop(selected_child);
        drop(declared_child);
        assert!(weak.upgrade().is_none());
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn owned_term_role_selection_advances_the_owner_through_nested_tuple_fields() {
        use crate::OwnedTermRolePath;

        let proof = execution_word_proof();
        let segment_id = SegmentId::new(1).unwrap();
        let outer_offset = WordOffset::new(0).unwrap();
        let inner_offset = WordOffset::new(3).unwrap();
        let words = vec![
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            proof.fragment_small(11).unwrap(),
            proof.fragment_local(
                super::super::FragmentReferenceKind::Boxed,
                segment_id,
                inner_offset,
            ),
            proof.fragment_header(ObjectKind::Tuple, 2).unwrap(),
            proof.fragment_small(22).unwrap(),
            proof.fragment_small(33).unwrap(),
        ];
        let starts = vec![
            proof.fragment_object_start(outer_offset, FragmentObjectShape::Tuple),
            proof.fragment_object_start(inner_offset, FragmentObjectShape::Tuple),
        ];
        let segment = proof.structural_fragment_segment(
            segment_id,
            WordCount::new(6).unwrap(),
            words,
            starts,
        );
        let root = proof.fragment_root_location(FragmentRootShape::Boxed, segment_id, outer_offset);
        let proof = proof
            .fragment_storage_seal_candidate(vec![segment], vec![root])
            .seal()
            .unwrap()
            .into_parts()
            .0;

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        let sealed = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        let mut roots = sealed.into_owned_roots().unwrap().into_terms();
        let source = roots.next().unwrap();
        assert!(roots.next().is_none());

        let selection = source
            .select_same_backing_roles(
                vec![
                    OwnedTermRolePath::root(),
                    OwnedTermRolePath::root()
                        .tuple_field(1)
                        .unwrap()
                        .tuple_field(1)
                        .unwrap(),
                ]
                .into_boxed_slice(),
            )
            .unwrap();
        let mut roles = selection.into_roles().into_iter();
        let returned_source = roles.next().unwrap();
        let nested_value = roles.next().unwrap();
        assert!(roles.next().is_none());
        let OwnedTermStorage::Inline(value) = &nested_value.storage else {
            panic!("the nested tuple field must retain its portable immediate")
        };
        assert_eq!(value.as_small(), Some(33));

        drop(returned_source);
        drop(nested_value);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);
    }

    #[test]
    fn owned_term_cohort_rejects_split_owners_and_retires_all_faults() {
        use core::convert::Infallible;

        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);
        assert_eq!(
            OwnedTermCohort::new(Vec::new()).unwrap_err(),
            OwnedTermCohortRejection::Empty
        );

        let owned_pair = || {
            let (proof, _, weak) = aliased_multi_root_structural_proof();
            let mut terms = fragment_domain
                .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
                .unwrap()
                .seal()
                .unwrap()
                .into_owned_roots()
                .unwrap()
                .into_terms();
            let first = terms.next().unwrap();
            let second = terms.next().unwrap();
            assert!(terms.next().is_none());
            (first, second, weak)
        };

        let before = fragment_domain.lifecycle_snapshot();
        let (first, first_alias, first_weak) = owned_pair();
        let (second, second_alias, second_weak) = owned_pair();
        drop(first_alias);
        drop(second_alias);
        assert_eq!(
            OwnedTermCohort::new(vec![first, second]).unwrap_err(),
            OwnedTermCohortRejection::MultipleFragmentBackings
        );
        assert!(first_weak.upgrade().is_none());
        assert!(second_weak.upgrade().is_none());
        assert_eq!(
            fragment_domain.lifecycle_snapshot().retirements,
            before.retirements + 2
        );

        for (point, preparation) in [
            (OwnedTermCohortStorageFault::Retained, false),
            (OwnedTermCohortStorageFault::PreparedRoles, true),
            (OwnedTermCohortStorageFault::PreparedRoots, true),
        ] {
            let (first, second, weak) = owned_pair();
            let before = fragment_domain.lifecycle_snapshot();
            arm_owned_term_cohort_storage_fault(point);
            if preparation {
                let cohort = OwnedTermCohort::new(vec![first, second]).unwrap();
                assert!(matches!(
                    cohort.prepare_same_vm_process_cohort_install(
                        |_| -> Result<AtomIndex, Infallible> {
                            unreachable!("compound values do not resolve atoms")
                        }
                    ),
                    Err(OwnedTermCohortPreparationRejection::Storage)
                ));
            } else {
                assert_eq!(
                    OwnedTermCohort::new(vec![first, second]).unwrap_err(),
                    OwnedTermCohortRejection::Storage
                );
            }
            assert!(weak.upgrade().is_none());
            assert_eq!(
                fragment_domain.lifecycle_snapshot().retirements,
                before.retirements + 1
            );
        }
        assert!(manifest_domain.conservation().is_fully_released());
    }

    #[test]
    fn owned_term_selected_promotion_publishes_complete_roots_and_retires_on_failure() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) = protocol(vm);

        let (proof, _report, weak) = aliased_multi_root_structural_proof();
        let detached = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap()
            .into_detached_root(1)
            .unwrap();
        let owned = detached.into_owned().unwrap();
        let OwnedTermStorage::FragmentRoot(root) = &owned.storage else {
            panic!("a selected compound root must remain Fragment-owned")
        };
        assert_eq!(root.resolve().unwrap().shape(), FragmentObjectShape::Cons);
        let published = fragment_domain.lifecycle_snapshot();
        assert_eq!(published.shared_root_publications, 1);
        assert_eq!(published.shared_root_capabilities, 2);
        assert_eq!(published.retirements, 0);
        drop(owned);
        assert!(weak.upgrade().is_none());
        assert_eq!(fragment_domain.lifecycle_snapshot().retirements, 1);
        assert_eq!(manifest_domain.conservation().retired_manifests, 1);

        let (proof, _report, weak) = aliased_multi_root_structural_proof();
        let sealed = fragment_domain
            .begin_local(proof, fragment_domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        arm_shared_root_publication_fault_after(1);
        assert!(matches!(
            sealed.into_owned_roots(),
            Err(OwnedTermPublicationRejection::Roots(
                SharedRootPublicationRejection::FaultInjected
            ))
        ));
        assert!(weak.upgrade().is_none());
        let rejected = fragment_domain.lifecycle_snapshot();
        assert_eq!(rejected.shared_root_publications, 1);
        assert_eq!(rejected.shared_root_capabilities, 2);
        assert_eq!(rejected.retirements, 2);
        assert_eq!(manifest_domain.conservation().retired_manifests, 2);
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
        // attempts to reacquire, that internal lock. This exact local manifest
        // is empty, so no carrier release exists on this path.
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
    fn combined_vm_owner_closes_fragment_before_manifest_and_preserves_retirement() {
        let vm = VmIdentityDomain::new();
        let (mut owner, domain) = FragmentProtocolVmOwner::new(vm).unwrap();
        let manifest_domain = domain.0.manifest.clone();
        let (proof, _, probe) = structural_proof();
        let sealed = domain
            .begin_local(proof, domain.empty_local_manifest().unwrap())
            .unwrap()
            .seal()
            .unwrap();
        assert!(probe.upgrade().is_some());
        drop(manifest_domain.begin_manifest::<()>().unwrap());

        owner.begin_close();
        assert_eq!(
            domain.empty_local_manifest().unwrap_err(),
            FragmentBuildRejection::DomainClosed
        );
        assert_eq!(
            manifest_domain.begin_manifest::<()>().err(),
            Some(ManifestDomainError::Terminal)
        );
        assert_eq!(domain.lifecycle_snapshot().live_registrations, 1);

        drop(sealed);
        assert!(probe.upgrade().is_none());
        let snapshot = domain.lifecycle_snapshot();
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.retirements, 1);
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
        // Payload carrier metadata retains allocation handles. Its requested
        // bytes are observed by the manifest and backing conservation laws,
        // rather than constrained to the previous container representation.
        assert_eq!(std::mem::size_of::<FragmentMagicOwner>(), 64);
        assert_eq!(std::mem::align_of::<FragmentMagicOwner>(), 8);
        assert_eq!(std::mem::size_of::<FragmentRegistration>(), 16);
        assert_eq!(
            std::mem::size_of::<FragmentDomainCounters>(),
            (19 + 7) * std::mem::size_of::<AtomicU64>(),
            "test builds retain event and heap-copy subtype evidence"
        );
    }

    #[test]
    fn exact_manifest_domain_and_vm_binding_reject_before_registration() {
        let vm = VmIdentityDomain::new();
        let (_first_owner, first_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_second_owner, second_manifest) = ExternalManifestVmOwner::new(vm.clone()).unwrap();
        let (_fragment_owner, fragment_domain) =
            FragmentVmOwner::new(vm.clone(), first_manifest).unwrap();
        let foreign_empty = LocalFragmentManifest {
            inner: second_manifest
                .begin_manifest::<FragmentLeaseCarrier>()
                .unwrap()
                .seal(),
        };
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
    fn vm_terminalization_rejects_local_manifests_and_seals() {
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
    }

    #[test]
    fn ordinary_drop_retires_each_unique_state_without_duplicate_cleanup() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, manifest_domain, _fragment_owner, fragment_domain) =
            protocol(vm.clone());
        let (proof, _report, building_probe) = structural_proof();
        let manifest = fragment_domain.empty_local_manifest().unwrap();
        let building = fragment_domain.begin_local(proof, manifest).unwrap();
        drop(building);
        assert!(building_probe.upgrade().is_none());

        let (sealed, sealed_probe) = sealed(&fragment_domain);
        drop(sealed);
        assert!(sealed_probe.upgrade().is_none());

        let snapshot = fragment_domain.lifecycle_snapshot();
        assert_eq!(snapshot.builds, 2);
        assert_eq!(snapshot.retirements, 2);
        assert_eq!(snapshot.live_registrations, 0);
        assert_eq!(snapshot.live_backing_requested_bytes, 0);
        assert_eq!(snapshot.live_backing_requested_allocations, 0);
        assert_eq!(manifest_domain.conservation().retired_manifests, 2);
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

    #[test]
    fn module_literal_external_identity_admission_refuses_then_retains_the_vm_entry() {
        let vm = VmIdentityDomain::new();
        let (_manifest_owner, _manifest_domain, _fragment_owner, domain) = protocol(vm.clone());
        let node = erly_symbols::Atom::known("literal-qualified@identity.test");
        let pid = Pid::external(erly_symbols::Pid::new(node.clone(), 11, 13, 43));
        let port = Port::external(erly_symbols::Port::new(node.clone(), 17, 43));
        let reference =
            Ref::external(erly_symbols::Ref::new(node.clone(), 43, &[19, 23, 29]).unwrap());
        let entries = || {
            Box::new([
                ModuleLiteralManifestEntry::external_pid(
                    pid.clone(),
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(1).unwrap(),
                ),
                ModuleLiteralManifestEntry::external_port(
                    port.clone(),
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(2).unwrap(),
                ),
                ModuleLiteralManifestEntry::external_ref(
                    reference.clone(),
                    SegmentId::new(1).unwrap(),
                    WordOffset::new(3).unwrap(),
                ),
            ])
        };
        vm.fail_next_node_identity_admission();
        assert!(matches!(
            domain.module_literal_manifest(entries()),
            Err(FragmentBuildRejection::ManifestStorage)
        ));
        assert_eq!(vm.retained_node_identity_count(&node), 0);
        let manifest = domain.module_literal_manifest(entries()).unwrap();
        assert_eq!(vm.retained_node_identity_count(&node), 3);
        drop(manifest);
        assert_eq!(vm.retained_node_identity_count(&node), 0);
    }
}
