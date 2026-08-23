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

use core::marker::PhantomData;
#[cfg(test)]
use std::cell::Cell;
use std::fmt;
use std::num::{NonZeroU32, NonZeroU64};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::binary_storage::BinaryOwnerLease;
#[cfg(test)]
use crate::binary_storage::{BinaryOwnerLeaseRejection, BinaryStorage};
use crate::external_manifest::{
    ExternalLeaseKind, ExternalManifest, ExternalManifestDomain, ExternalOwnerGeneration,
    ManifestDomainError, ManifestGeneration, ManifestLeaseId,
};
#[cfg(test)]
use crate::external_manifest::{
    ManifestAcquireFailure, ManifestBuilder, ManifestLeaseMetadata, ManifestSegment,
};
use crate::vm_identity::{
    FragmentGenerationMintError, LocalReferenceProjectionRejection, ValidatedLocalIdentityPayload,
};
use crate::{MagicPayload, Pid, Port, Ref, ResourceRef, VmIdentityDomain};

#[cfg(test)]
use super::MAX_EXECUTION_EXTERNAL_OWNER_SLOT;
#[cfg(test)]
use super::StructuralFragmentSealReport;
use super::structural_fragment::{
    FragmentBinaryProjection, FragmentManifestProjection, FragmentNumericProjection,
    FragmentProjectionRejection, ResolvedFragmentRoot, ValidatedFragmentRootTable,
};
use super::term_domain::{
    FragmentHeapCopyBinding, FragmentHeapCopyBindingRejection, FragmentHeapCopyDestination,
    TermDomainClockRejection,
};
use super::{FragmentBackingRejection, FragmentBackingV1, ValidatedFragmentStorageProof};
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
    static CONTAINED_BINARY_OWNER_DROP_FAULT: std::cell::RefCell<Option<Arc<AtomicU64>>> = const {
        std::cell::RefCell::new(None)
    };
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

#[allow(
    dead_code,
    reason = "proof-only manifest source constructors are erased from production"
)]
enum FragmentLeaseOwner {
    Binary(BinaryOwnerLease),
    Resource(Box<[ResourceRef]>),
    Magic(Box<[FragmentMagicOwner]>),
    ExternalIdentity(Box<[FragmentExternalIdentityOwner]>),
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

const _: () = {
    assert!(core::mem::size_of::<ContainedFragmentLeaseOwner>() == 32);
};

impl ContainedFragmentLeaseOwner {
    #[cfg(test)]
    fn binary(owner: BinaryOwnerLease) -> Self {
        Self(Some(FragmentLeaseOwner::Binary(owner)))
    }

    #[cfg(test)]
    fn resource(owner: Box<[ResourceRef]>) -> Self {
        assert_eq!(owner.len(), 1, "one Resource locus owns one manifest entry");
        Self(Some(FragmentLeaseOwner::Resource(owner)))
    }

    #[cfg(test)]
    fn magic(owner: Box<[FragmentMagicOwner]>) -> Self {
        assert_eq!(owner.len(), 1, "one MagicRef locus owns one manifest entry");
        Self(Some(FragmentLeaseOwner::Magic(owner)))
    }

    #[cfg(test)]
    fn external_identity(owner: Box<[FragmentExternalIdentityOwner]>) -> Self {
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
        }
    }

    fn magic_owner(&self) -> Option<&FragmentMagicOwner> {
        match self.0.as_ref().expect("live contained Fragment owner") {
            FragmentLeaseOwner::Binary(_)
            | FragmentLeaseOwner::Resource(_)
            | FragmentLeaseOwner::ExternalIdentity(_) => None,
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
            | FragmentLeaseOwner::Magic(_) => None,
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
        }
    }

    #[cfg(test)]
    fn clone_binary_exact(&self) -> Option<Self> {
        Some(Self::binary(self.binary_owner()?.clone_exact()))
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

#[cfg(test)]
struct ContainedResourceRef(Option<ResourceRef>);

#[cfg(test)]
impl ContainedResourceRef {
    fn new(resource: ResourceRef) -> Self {
        Self(Some(resource))
    }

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

#[cfg(test)]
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

#[cfg(test)]
struct ContainedFragmentMagicOwner(Option<FragmentMagicOwner>);

#[cfg(test)]
impl ContainedFragmentMagicOwner {
    fn new(identity: Ref, payload: MagicPayload) -> Self {
        Self(Some(FragmentMagicOwner { identity, payload }))
    }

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

#[cfg(test)]
fn exact_resource_owner_box(
    mut owner: ContainedResourceRef,
) -> Result<Box<[ResourceRef]>, ContainedResourceRef> {
    let mut owners = Vec::new();
    if RESOURCE_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || owners.try_reserve_exact(1).is_err()
        || RESOURCE_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false))
        || owners.capacity() != 1
    {
        return Err(owner);
    }
    owners.push(owner.take());
    assert_eq!(
        owners.len(),
        1,
        "one Resource locus owns one manifest entry"
    );
    assert_eq!(owners.capacity(), 1, "exact Resource owner box stays exact");
    Ok(owners.into_boxed_slice())
}

#[cfg(test)]
fn exact_magic_owner_box(
    mut owner: ContainedFragmentMagicOwner,
) -> Result<Box<[FragmentMagicOwner]>, ContainedFragmentMagicOwner> {
    let mut owners = Vec::new();
    if MAGIC_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || owners.try_reserve_exact(1).is_err()
        || MAGIC_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false))
        || owners.capacity() != 1
    {
        return Err(owner);
    }
    owners.push(owner.take());
    assert_eq!(
        owners.len(),
        1,
        "one MagicRef locus owns one manifest entry"
    );
    assert_eq!(owners.capacity(), 1, "exact MagicRef owner box stays exact");
    Ok(owners.into_boxed_slice())
}

#[cfg(test)]
fn exact_external_identity_owner_box(
    owner: FragmentExternalIdentityOwner,
) -> Result<Box<[FragmentExternalIdentityOwner]>, FragmentExternalIdentityOwner> {
    let mut owners = Vec::new();
    if EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT.with(|armed| armed.replace(false))
        || owners.try_reserve_exact(1).is_err()
        || EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT.with(|armed| armed.replace(false))
        || owners.capacity() != 1
    {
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
    Ok(owners.into_boxed_slice())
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
    pub(super) fn ptr_eq(self, other: Self) -> bool {
        self.owner.ptr_eq(other.owner)
    }

    #[cfg(test)]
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

/// Move-only whole-owner handoff used only by Fragment-to-B5 copy planning.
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
                    if owner.validate().is_err() {
                        rejection = Some(FragmentBuildRejection::BinaryManifestOwner);
                        return Ok(());
                    }
                    let Some(accessible_bits) = owner.accessible_bit_len() else {
                        rejection = Some(FragmentBuildRejection::BinaryManifestOwner);
                        return Ok(());
                    };
                    let Some(end) = bit_start.checked_add(bit_len) else {
                        rejection = Some(FragmentBuildRejection::BinaryManifestWindow);
                        return Ok(());
                    };
                    let small_is_exact_forced = bit_len > 512
                        || (owner.is_forced_retained()
                            && bit_start == 0
                            && bit_len == accessible_bits);
                    if end > accessible_bits
                        || !small_is_exact_forced
                        || (kind == ObjectKind::Binary
                            && (!bit_start.is_multiple_of(8) || !bit_len.is_multiple_of(8)))
                    {
                        rejection = Some(FragmentBuildRejection::BinaryManifestWindow);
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

impl RootId {
    pub(super) fn same_identity(&self, other: &Self) -> bool {
        Weak::ptr_eq(&self.domain, &other.domain)
            && self.generation == other.generation
            && self.ordinal == other.ordinal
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
    live_manifest_requested_bytes: AtomicU64,
    live_manifest_requested_allocations: AtomicU64,
    live_manifest_retained_binary_bytes: AtomicU64,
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
            .begin_manifest::<FragmentLeaseCarrier>()
            .map(|builder| LocalFragmentManifest {
                inner: builder.seal(),
            })
            .map_err(FragmentBuildRejection::ManifestDomain)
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
            .and_then(|total| total.checked_add(manifest_requested_allocations))
            .expect("registered Fragment total allocation accounting was preflighted")
    }

    pub(super) const fn fragment_storage(&self) -> &FragmentBackingV1 {
        &self.fragment_storage
    }

    pub(super) fn joined_binary_projection(
        &self,
        resolved: ResolvedFragmentRoot,
    ) -> Result<JoinedFragmentBinaryProjection<'_>, FragmentBuildRejection> {
        let projection = self
            .fragment_storage
            .binary_projection(resolved)
            .map_err(|_| FragmentBuildRejection::ManifestLocus)?;
        let FragmentBinaryProjection::Leased {
            kind,
            bit_len,
            bit_start,
            lease_id,
            ..
        } = projection
        else {
            let FragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            } = projection
            else {
                unreachable!("binary projection is closed")
            };
            return Ok(JoinedFragmentBinaryProjection::Inline {
                kind,
                bit_len,
                data,
            });
        };
        let id = ManifestLeaseId::from_raw_for_fragment_join(lease_id);
        let carrier = self
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.inner.lease(id))
            .map(|lease| lease.carrier())
            .ok_or(FragmentBuildRejection::ManifestLeaseId)?;
        Ok(JoinedFragmentBinaryProjection::Leased {
            kind,
            bit_len,
            bit_start,
            owner: carrier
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
        Ok(match self.external_identity_owner(resolved)? {
            Some(owner) => Some(match owner.clone_exact() {
                FragmentExternalIdentityOwner::Ref(identity) => {
                    B5ExternalIdentityHandoff::Ref(identity)
                }
                FragmentExternalIdentityOwner::Port(identity) => {
                    B5ExternalIdentityHandoff::Port(identity)
                }
                FragmentExternalIdentityOwner::Pid(identity) => {
                    B5ExternalIdentityHandoff::Pid(identity)
                }
            }),
            None => None,
        })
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

    pub(super) fn fragment_identity(&self) -> UniqueFragmentIdentity {
        self.backing().identity()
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
    use crate::external_manifest::ExternalManifestVmOwner;
    use crate::{
        ErasedResource, FragmentBigIntSign, FragmentObjectShape, FragmentRootLocation,
        FragmentRootShape, FragmentStorageSealCandidate, ObjectKind, SegmentId,
        StructuralFragmentSegment, VmIdentityRuntimeOwner, WordCount, WordOffset,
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
        assert_eq!(report, (352, 2));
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
        assert_eq!(snapshot.live_manifest_requested_bytes, 352);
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
        assert_eq!(manifest.retained_storage_report(), Some((384, 2)));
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
        let building = domain
            .begin_local(magic_pair_structural_proof(1, 2), builder.seal())
            .unwrap();
        assert_eq!(
            domain.lifecycle_snapshot().live_manifest_requested_bytes,
            448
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
            assert_eq!(manifest.retained_storage_report(), Some((384, 2)));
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
        assert_eq!(manifest.retained_storage_report(), Some((416, 3)));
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
        assert_eq!(manifest.retained_storage_report(), Some((448, 3)));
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
        assert_eq!(manifest.retained_storage_report(), Some((352, 2)));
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
        assert_eq!(manifest.retained_storage_report(), Some((384, 3)));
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
            assert_eq!(manifest.retained_storage_report(), Some((352, 2)));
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
        assert_eq!(report, (320, 1));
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
        assert_eq!(std::mem::size_of::<LocalFragmentManifest>(), 48);
        assert_eq!(std::mem::size_of::<ContainedFragmentLeaseOwner>(), 32);
        assert_eq!(std::mem::size_of::<FragmentMagicOwner>(), 64);
        assert_eq!(std::mem::align_of::<FragmentMagicOwner>(), 8);
        assert_eq!(std::mem::size_of::<FragmentLeaseCarrier>(), 56);
        assert_eq!(std::mem::size_of::<FragmentBinarySourceGroup>(), 48);
        assert_eq!(std::mem::size_of::<FragmentManifestBuilder>(), 56);
        assert_eq!(std::mem::size_of::<FragmentRegistration>(), 16);
        assert_eq!(std::mem::size_of::<SealedFragmentBacking>(), 128);
        assert_eq!(
            std::mem::size_of::<FragmentDomainCounters>(),
            (19 + 7) * std::mem::size_of::<AtomicU64>(),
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
}
