//! Test-only fault seams and fixtures for fragment_lifecycle.

use super::*;

#[cfg(test)]
std::thread_local! {
    pub(super) static POST_JOIN_LIFECYCLE_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static SHARED_ROOT_PUBLICATION_FAULT_AFTER: Cell<Option<usize>> = const { Cell::new(None) };
    pub(super) static MANIFEST_JOIN_STORAGE_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static RESOURCE_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static RESOURCE_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static MAGIC_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static MAGIC_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT: Cell<bool> = const { Cell::new(false) };
    pub(super) static OWNED_TERM_COHORT_STORAGE_FAULT: Cell<Option<OwnedTermCohortStorageFault>> = const {
        Cell::new(None)
    };
    pub(super) static CONTAINED_BINARY_OWNER_DROP_FAULT: std::cell::RefCell<Option<Arc<AtomicU64>>> = const {
        std::cell::RefCell::new(None)
    };
}

#[cfg(test)]
pub(super) fn arm_owned_term_cohort_storage_fault(point: OwnedTermCohortStorageFault) {
    OWNED_TERM_COHORT_STORAGE_FAULT.with(|armed| armed.set(Some(point)));
}

#[cfg(test)]
pub(super) struct ContainedOwnerPanicPayload(pub(super) Arc<AtomicU64>);

#[cfg(test)]
impl Drop for ContainedOwnerPanicPayload {
    fn drop(&mut self) {
        increment(&self.0, "contained owner panic payload drop");
        panic!("hostile contained owner panic payload drop");
    }
}

#[cfg(test)]
pub(super) fn arm_contained_binary_owner_drop_fault(payload_drops: Arc<AtomicU64>) {
    CONTAINED_BINARY_OWNER_DROP_FAULT.with(|armed| {
        assert!(
            armed.borrow_mut().replace(payload_drops).is_none(),
            "contained owner fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_manifest_join_storage_fault() {
    MANIFEST_JOIN_STORAGE_FAULT.with(|armed| {
        assert!(!armed.replace(true), "manifest join fault already armed");
    });
}

#[cfg(test)]
pub(super) fn arm_resource_owner_box_reserve_fault() {
    RESOURCE_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "Resource owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_resource_owner_box_capacity_fault() {
    RESOURCE_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "Resource owner box capacity fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_magic_owner_box_reserve_fault() {
    MAGIC_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "MagicRef owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_magic_owner_box_capacity_fault() {
    MAGIC_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "MagicRef owner box capacity fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_external_identity_owner_box_reserve_fault() {
    EXTERNAL_IDENTITY_OWNER_BOX_RESERVE_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "external identity owner box reserve fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_external_identity_owner_box_capacity_fault() {
    EXTERNAL_IDENTITY_OWNER_BOX_CAPACITY_FAULT.with(|armed| {
        assert!(
            !armed.replace(true),
            "external identity owner box capacity fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn arm_post_join_lifecycle_fault() {
    POST_JOIN_LIFECYCLE_FAULT.with(|armed| {
        assert!(!armed.replace(true), "post-join fault already armed");
    });
}

#[cfg(test)]
pub(super) fn inject_post_join_lifecycle_fault() {
    if POST_JOIN_LIFECYCLE_FAULT.with(|armed| armed.replace(false)) {
        panic!("deterministic post-join lifecycle fault");
    }
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_shared_root_publication_fault_after(published: usize) {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| {
        assert!(
            armed.replace(Some(published)).is_none(),
            "shared-root publication fault already armed"
        );
    });
}

#[cfg(test)]
pub(super) fn inject_shared_root_publication_fault(published: usize) -> bool {
    SHARED_ROOT_PUBLICATION_FAULT_AFTER.with(|armed| {
        if armed.get() == Some(published) {
            armed.set(None);
            true
        } else {
            false
        }
    })
}

#[cfg(test)]
impl FragmentManifestBuilder {
    pub(in crate::execution_word) fn acquire(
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

    pub(in crate::execution_word) fn acquire_resource(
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

    pub(in crate::execution_word) fn acquire_magic(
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

    pub(in crate::execution_word) fn acquire_external_identity(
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

    pub(in crate::execution_word) fn seal(self) -> LocalFragmentManifest {
        LocalFragmentManifest {
            inner: self.inner.seal(),
        }
    }
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentBinarySourceGroup {
    pub(super) owner: ContainedFragmentLeaseOwner,
    pub(super) owner_generation: ExternalOwnerGeneration,
    pub(super) domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentResourceSourceGroup {
    pub(super) owner: ContainedResourceRef,
    pub(super) owner_generation: ExternalOwnerGeneration,
    pub(super) domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentMagicSourceGroup {
    pub(super) owner: ContainedFragmentMagicOwner,
    pub(super) owner_generation: ExternalOwnerGeneration,
    pub(super) domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentExternalIdentitySourceGroup {
    pub(super) owner: FragmentExternalIdentityOwner,
    pub(super) owner_generation: ExternalOwnerGeneration,
    pub(super) domain: Weak<FragmentDomainState>,
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentManifestBuilder {
    pub(super) inner: ManifestBuilder<FragmentLeaseCarrier>,
    pub(super) domain: FragmentVmDomain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) enum FragmentBinarySourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    Owner(BinaryOwnerLeaseRejection),
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentBinarySourceFailure {
    pub(in crate::execution_word) storage: BinaryStorage,
    pub(in crate::execution_word) rejection: FragmentBinarySourceRejection,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) enum FragmentResourceSourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) enum FragmentMagicSourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    ForeignInternal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) enum FragmentExternalIdentitySourceRejection {
    DomainClosed,
    VmTerminal,
    GenerationExhausted,
    InternalIdentity,
}

#[derive(Debug)]
#[cfg(test)]
pub(in crate::execution_word) struct FragmentExternalIdentitySourceFailure {
    pub(super) owner: FragmentExternalIdentityOwner,
    pub(in crate::execution_word) rejection: FragmentExternalIdentitySourceRejection,
}

#[cfg(test)]
impl FragmentExternalIdentitySourceFailure {
    pub(super) fn into_owner(self) -> FragmentExternalIdentityOwner {
        self.owner
    }
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentResourceSourceFailure {
    pub(super) resource: ContainedResourceRef,
    pub(in crate::execution_word) rejection: FragmentResourceSourceRejection,
}

#[cfg(test)]
impl FragmentResourceSourceFailure {
    pub(in crate::execution_word) fn into_resource(self) -> ResourceRef {
        self.resource.into_resource()
    }
}

#[cfg(test)]
pub(in crate::execution_word) struct FragmentMagicSourceFailure {
    pub(super) owner: ContainedFragmentMagicOwner,
    pub(in crate::execution_word) rejection: FragmentMagicSourceRejection,
}

#[cfg(test)]
impl FragmentMagicSourceFailure {
    pub(in crate::execution_word) fn into_parts(self) -> (Ref, MagicPayload) {
        self.owner.into_parts()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg(test)]
pub(in crate::execution_word) enum FragmentManifestAcquireRejection {
    ForeignDomain,
    EntryLimit,
    Storage,
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::execution_word) struct FragmentHeapCopyLifecycleSnapshot {
    pub(in crate::execution_word) admission_attempts: u64,
    pub(in crate::execution_word) admitted_sources: u64,
    pub(in crate::execution_word) domain_rejections: u64,
    pub(in crate::execution_word) owner_generation_rejections: u64,
    pub(in crate::execution_word) scope_epoch_rejections: u64,
    pub(in crate::execution_word) destination_terminal_rejections: u64,
    pub(in crate::execution_word) accounting_panics: u64,
}

#[cfg(test)]
thread_local! {
    pub(super) static FRAGMENT_HEAP_COPY_RETIRE_PANIC: Cell<bool> = const { Cell::new(false) };
    pub(super) static FRAGMENT_HEAP_COPY_ADMISSION_PANIC: Cell<bool> = const { Cell::new(false) };
    pub(super) static FRAGMENT_HEAP_COPY_REJECTION_PANIC: Cell<bool> = const { Cell::new(false) };
    pub(super) static FRAGMENT_HEAP_COPY_TRANSFER_PANIC: Cell<bool> = const { Cell::new(false) };
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_fragment_heap_copy_retire_panic_for_test() {
    FRAGMENT_HEAP_COPY_RETIRE_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_fragment_heap_copy_admission_panic_for_test() {
    FRAGMENT_HEAP_COPY_ADMISSION_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_fragment_heap_copy_rejection_panic_for_test() {
    FRAGMENT_HEAP_COPY_REJECTION_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(in crate::execution_word) fn arm_fragment_heap_copy_transfer_panic_for_test() {
    FRAGMENT_HEAP_COPY_TRANSFER_PANIC.with(|armed| armed.set(true));
}

#[cfg(test)]
pub(super) fn record_heap_copy_admission_rejection(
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
pub(super) fn record_heap_copy_clock_rejection(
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
