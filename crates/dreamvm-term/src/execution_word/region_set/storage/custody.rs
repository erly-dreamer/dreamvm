//! Pin custody shared by resumable sessions across a whole-owner thread move.
//!
//! Each session is one generic type over [`PinCustody`]. The seated form holds
//! thread-bound resident pins and may run. The detached form holds the same
//! pins as inert receipts and rejoins only its original owner publication.

#![forbid(unsafe_code)]

use super::*;

/// Which side of a whole-owner thread move a resumable session is on.
///
/// `Seated` progress holds thread-bound resident pins and may run.
/// `Detached` progress holds the same pins as inert receipts: it is `Send`,
/// exposes no projection, and rejoins only its original owner publication.
#[doc(hidden)]
pub trait PinCustody: Sized {
    /// The pin representation held on this side of the move.
    type Pin;
    /// The opposite side of the move.
    type Other: PinCustody<Other = Self>;

    /// Cross one pin to the opposite side without validating it.
    fn cross_pin(pin: Self::Pin) -> <Self::Other as PinCustody>::Pin;

    /// Revalidate one pin against its original owner publication.
    fn validate_pin(
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        pin: &Self::Pin,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection>;
}

/// Progress that holds thread-bound resident pins and may run.
#[doc(hidden)]
pub enum Seated {}

/// Progress that holds inert pin receipts and may only be moved.
#[doc(hidden)]
pub enum Detached {}

impl PinCustody for Seated {
    type Pin = RegionSetPinnedTerm;
    type Other = Detached;

    fn cross_pin(pin: RegionSetPinnedTerm) -> RegionSetPinnedTermTransfer {
        let RegionSetPinnedTerm {
            stamp,
            word,
            _thread_bound: _,
        } = pin;
        RegionSetPinnedTermTransfer { stamp, word }
    }

    fn validate_pin(
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTerm,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        owner
            .validate_pin_transfer(lease, pin)
            .map_err(RegionSetSemanticWorkspaceTransferRejection::Pin)
    }
}

impl PinCustody for Detached {
    type Pin = RegionSetPinnedTermTransfer;
    type Other = Seated;

    fn cross_pin(pin: RegionSetPinnedTermTransfer) -> RegionSetPinnedTerm {
        let RegionSetPinnedTermTransfer { stamp, word } = pin;
        RegionSetPinnedTerm {
            stamp,
            word,
            _thread_bound: PhantomData,
        }
    }

    fn validate_pin(
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTermTransfer,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        let pin = RegionSetPinnedTerm {
            stamp: pin.stamp.clone(),
            word: pin.word,
            _thread_bound: PhantomData,
        };
        owner
            .validate_pin_transfer(lease, &pin)
            .map_err(RegionSetSemanticWorkspaceTransferRejection::Pin)
    }
}

pub(super) fn validate_semantic_transfer_identity(
    owner: &RegionSetOwner,
    lease: &SchedulerTermLease,
    identity: Option<&RegionRootScanIdentity>,
) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
    owner
        .root_scan_identity(lease)
        .map_err(RegionSetSemanticWorkspaceTransferRejection::TermDomain)?;
    if let Some(identity) = identity {
        owner
            .validate_root_scan_identity(identity)
            .map_err(RegionSetSemanticWorkspaceTransferRejection::Root)?;
    }
    Ok(())
}

impl<C: PinCustody> PreparedGetMapElementsValue<C> {
    pub(super) fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        match self {
            Self::Resident(pin) => C::validate_pin(owner, lease, pin),
            Self::Imported(_) => Ok(()),
        }
    }

    pub(super) fn into_custody(self) -> PreparedGetMapElementsValue<C::Other> {
        match self {
            Self::Resident(pin) => PreparedGetMapElementsValue::Resident(C::cross_pin(pin)),
            Self::Imported(root) => PreparedGetMapElementsValue::Imported(root),
        }
    }
}

impl<C: PinCustody> PreparedGetMapElementsSelection<C> {
    fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        for value in &self.values {
            value.validate_custody(owner, lease)?;
        }
        Ok(())
    }

    fn into_custody(
        self,
        mut values: Vec<PreparedGetMapElementsValue<C::Other>>,
    ) -> PreparedGetMapElementsSelection<C::Other> {
        let Self {
            expected,
            identity,
            qualification,
            matches,
            values: original_values,
        } = self;
        for value in original_values {
            values.push(value.into_custody());
        }
        PreparedGetMapElementsSelection {
            expected,
            identity,
            qualification,
            matches,
            values,
        }
    }
}

impl<C: PinCustody> PreparedLexicalSemanticWorkspaceIn<C> {
    pub(super) fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        validate_semantic_transfer_identity(
            owner,
            lease,
            self.operation.as_ref().map(|operation| &operation.identity),
        )?;
        let selection = self.get_map_elements.as_ref();
        validate_semantic_transfer_identity(
            owner,
            lease,
            selection.and_then(|s| s.identity.as_ref()),
        )?;
        if let Some(selection) = selection {
            selection.validate_custody(owner, lease)?;
        }
        Ok(())
    }

    /// Validate, then admit empty storage for the destination side `D`.
    pub(super) fn custody_storage<D: PinCustody>(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedLexicalSemanticWorkspaceStorage<D>,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.validate_custody(owner, lease)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(
                self.get_map_elements
                    .as_ref()
                    .map_or(0, |s| s.values.capacity()),
            )
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        Ok(PreparedLexicalSemanticWorkspaceStorage(values))
    }

    pub(super) fn into_custody(
        self,
        storage: PreparedLexicalSemanticWorkspaceStorage<C::Other>,
    ) -> PreparedLexicalSemanticWorkspaceIn<C::Other> {
        let PreparedLexicalSemanticWorkspaceStorage(values) = storage;
        assert!(values.is_empty());
        assert!(values.capacity() >= self.get_map_elements.as_ref().map_or(0, |s| s.values.len()));
        let Self {
            instruction_barrier,
            operand_sequence,
            operation,
            map_membership,
            pair_tasks,
            pair_seen,
            hash_tasks,
            hash_seen,
            hash_returned,
            scalar_cursor,
            pending_pair_capacity,
            pending_hash_capacity,
            get_map_elements,
        } = self;
        let get_map_elements = get_map_elements.map(|selection| selection.into_custody(values));
        PreparedLexicalSemanticWorkspaceIn {
            instruction_barrier,
            operand_sequence,
            operation,
            map_membership,
            pair_tasks,
            pair_seen,
            hash_tasks,
            hash_seen,
            hash_returned,
            scalar_cursor,
            pending_pair_capacity,
            pending_hash_capacity,
            get_map_elements,
        }
    }
}

impl PreparedLexicalSemanticWorkspace {
    /// Admit all storage while the complete original interpreter stays intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedLexicalSemanticWorkspaceOwnerTransferStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Admit empty inverse buffers before withdrawing this unchanged source.
    /// The storage stays on the source worker and owns no roots or owner receipt.
    ///
    /// # Errors
    /// Returns allocation, publication, lease or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Consume the unchanged source with its preadmitted storage.
    /// This recovers no root or destination authority.
    ///
    /// # Panics
    /// Panics if the supplied storage cannot hold this unchanged source.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: PreparedLexicalSemanticWorkspaceOwnerTransferStorage,
    ) -> PreparedLexicalSemanticWorkspaceTransfer {
        self.into_custody(storage)
    }
}

impl PreparedLexicalSemanticWorkspaceTransfer {
    /// Admit all storage while the complete original interpreter stays intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns publication, lease or pin refusal without consumption.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        self.validate_custody(owner, lease)
    }

    /// Consume the unchanged source with its preadmitted storage.
    /// This recovers no root or destination authority.
    ///
    /// # Panics
    /// Panics if the supplied storage cannot hold this unchanged source.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
    ) -> PreparedLexicalSemanticWorkspace {
        self.into_custody(storage)
    }
}

impl<C: PinCustody> PreparedGetMapElementsSelectionBatchIn<C> {
    pub(super) fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        validate_semantic_transfer_identity(owner, lease, Some(&self.identity))?;
        for value in &self.values {
            value.validate_custody(owner, lease)?;
        }
        Ok(())
    }

    /// Validate, then admit empty storage for the destination side `D`.
    pub(super) fn custody_storage<D: PinCustody>(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedGetMapElementsSelectionBatchStorage<D>,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.validate_custody(owner, lease)?;
        let mut values = Vec::new();
        values
            .try_reserve_exact(self.values.capacity())
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        Ok(PreparedGetMapElementsSelectionBatchStorage(values))
    }

    pub(super) fn into_custody(
        self,
        storage: PreparedGetMapElementsSelectionBatchStorage<C::Other>,
    ) -> PreparedGetMapElementsSelectionBatchIn<C::Other> {
        let PreparedGetMapElementsSelectionBatchStorage(mut values) = storage;
        assert!(values.is_empty());
        assert!(values.capacity() >= self.values.len());
        let Self {
            identity,
            qualification,
            values: original_values,
        } = self;
        for value in original_values {
            values.push(value.into_custody());
        }
        PreparedGetMapElementsSelectionBatchIn {
            identity,
            qualification,
            values,
        }
    }
}

impl PreparedGetMapElementsSelectionBatch {
    /// Admit all buffers before consuming the unchanged selected cohort.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Convert the unchanged cohort using its preadmitted buffers.
    ///
    /// # Panics
    /// Panics if storage is populated or cannot contain the selected values.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
    ) -> PreparedGetMapElementsSelectionBatchTransfer {
        self.into_custody(storage)
    }
}

impl PreparedGetMapElementsSelectionBatchTransfer {
    /// Admit all buffers before consuming the unchanged selected cohort.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        self.validate_custody(owner, lease)
    }

    /// Convert the unchanged cohort using its preadmitted buffers.
    ///
    /// # Panics
    /// Panics if storage is populated or cannot contain the selected values.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
    ) -> PreparedGetMapElementsSelectionBatch {
        self.into_custody(storage)
    }
}

impl<C: PinCustody> PreparedMapUpdateHybridScheduleIn<C> {
    pub(super) fn into_custody(
        self,
        storage: PreparedLexicalSemanticWorkspaceStorage<C::Other>,
    ) -> PreparedMapUpdateHybridScheduleIn<C::Other> {
        let Self {
            parent_role,
            requester,
            version,
            entries,
            permutation,
            order_phase,
            state,
            mode,
            bindings,
            order_semantic,
        } = self;
        let order_semantic = order_semantic.into_custody(storage);
        PreparedMapUpdateHybridScheduleIn {
            parent_role,
            requester,
            version,
            entries,
            permutation,
            order_phase,
            state,
            mode,
            bindings,
            order_semantic,
        }
    }
}

impl<C: PinCustody> PreparedMapUpdateResidentMapScheduleIn<C> {
    fn into_custody(
        self,
        storage: PreparedLexicalSemanticWorkspaceStorage<C::Other>,
    ) -> PreparedMapUpdateResidentMapScheduleIn<C::Other> {
        match self {
            Self::Hybrid(schedule) => {
                PreparedMapUpdateResidentMapScheduleIn::Hybrid(schedule.into_custody(storage))
            }
            Self::Direct(schedule) => PreparedMapUpdateResidentMapScheduleIn::Direct(
                PreparedMapUpdateDirectHamtScheduleIn {
                    parent_role: schedule.parent_role,
                    selected: schedule.selected,
                    physical: schedule.physical,
                    canonical: schedule.canonical,
                    order_semantic: schedule.order_semantic.into_custody(storage),
                },
            ),
        }
    }
}

impl<C: PinCustody> PreparedMapUpdateCandidateSemanticWorkspaceIn<C> {
    pub(super) fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        validate_semantic_transfer_identity(owner, lease, self.resident_publication.as_ref())?;
        self.semantic.validate_custody(owner, lease)?;
        for schedule in &self.map_schedules {
            schedule.order_semantic().validate_custody(owner, lease)?;
        }
        Ok(())
    }

    /// Validate, then admit empty storage for the destination side `D`.
    ///
    /// Selected values and Hybrid-order values reserve by capacity or length
    /// exactly as the converted source will fill them: canonical capacity is
    /// what lets a rollback reuse its preadmitted buffers.
    pub(super) fn custody_storage<D: PinCustody>(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticWorkspaceStorage<D>,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        validate_semantic_transfer_identity(owner, lease, self.resident_publication.as_ref())?;
        let semantic = self.semantic.custody_storage::<D>(owner, lease)?;
        let mut hybrid_semantics = Vec::new();
        let mut map_schedules = Vec::new();
        hybrid_semantics
            .try_reserve_exact(self.map_schedules.len())
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        map_schedules
            .try_reserve_exact(self.map_schedules.capacity())
            .map_err(|_| RegionSetSemanticWorkspaceTransferRejection::Allocation)?;
        for schedule in &self.map_schedules {
            hybrid_semantics.push(
                schedule
                    .order_semantic()
                    .custody_storage::<D>(owner, lease)?,
            );
        }
        Ok(PreparedMapUpdateCandidateSemanticWorkspaceStorage {
            semantic,
            hybrid_semantics,
            map_schedules,
        })
    }

    pub(super) fn into_custody(
        self,
        storage: PreparedMapUpdateCandidateSemanticWorkspaceStorage<C::Other>,
    ) -> PreparedMapUpdateCandidateSemanticWorkspaceIn<C::Other> {
        let PreparedMapUpdateCandidateSemanticWorkspaceStorage {
            semantic: semantic_storage,
            hybrid_semantics,
            map_schedules: mut schedules,
        } = storage;
        assert_eq!(hybrid_semantics.len(), self.map_schedules.len());
        assert!(schedules.is_empty());
        assert!(schedules.capacity() >= self.map_schedules.len());
        let Self {
            receipt_update_generation,
            routed_lookup,
            receipt_source,
            receipt_pair,
            receipt_plan,
            receipt_store,
            route_hash,
            route_base_candidate_count,
            route_base_depth,
            route_overlay_candidate_count,
            route_overlay_depth,
            candidate,
            pending_resident_root,
            pending_resident_role,
            pending_resident_root_after_pair,
            pending_resident_role_after_pair,
            resident_publication,
            resident_identities,
            resident_roles,
            pending_resident_identity_capacity,
            flat_snapshot_entry,
            pending_direct_hamt_snapshot,
            map_schedules,
            cancellation_bindings,
            map_schedule_indices,
            pending_hybrid_schedule,
            pending_binding_parent_role,
            pending_binding_task_target,
            pending_root_binding,
            pending_binding_need,
            bindings,
            semantic,
        } = self;
        let semantic = semantic.into_custody(semantic_storage);
        for (schedule, values) in map_schedules.into_iter().zip(hybrid_semantics) {
            schedules.push(schedule.into_custody(values));
        }
        let map_schedules = schedules;
        PreparedMapUpdateCandidateSemanticWorkspaceIn {
            receipt_update_generation,
            routed_lookup,
            receipt_source,
            receipt_pair,
            receipt_plan,
            receipt_store,
            route_hash,
            route_base_candidate_count,
            route_base_depth,
            route_overlay_candidate_count,
            route_overlay_depth,
            candidate,
            pending_resident_root,
            pending_resident_role,
            pending_resident_root_after_pair,
            pending_resident_role_after_pair,
            resident_publication,
            resident_identities,
            resident_roles,
            pending_resident_identity_capacity,
            flat_snapshot_entry,
            pending_direct_hamt_snapshot,
            map_schedules,
            cancellation_bindings,
            map_schedule_indices,
            pending_hybrid_schedule,
            pending_binding_parent_role,
            pending_binding_task_target,
            pending_root_binding,
            pending_binding_need,
            bindings,
            semantic,
        }
    }
}

impl PreparedMapUpdateCandidateSemanticWorkspace {
    /// Admit all storage while the complete original interpreter stays intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Admit empty inverse buffers before withdrawing this unchanged source.
    /// The storage stays on the source worker and owns no roots or owner receipt.
    ///
    /// # Errors
    /// Returns allocation, publication, lease or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Consume the unchanged source with its preadmitted storage.
    /// This recovers no root or destination authority.
    ///
    /// # Panics
    /// Panics if the supplied storage cannot hold this unchanged source.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
    ) -> PreparedMapUpdateCandidateSemanticWorkspaceTransfer {
        self.into_custody(storage)
    }
}

impl PreparedMapUpdateCandidateSemanticWorkspaceTransfer {
    /// Admit all storage while the complete original interpreter stays intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns publication, lease or pin refusal without consumption.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        self.validate_custody(owner, lease)
    }

    /// Consume the unchanged source with its preadmitted storage.
    /// This recovers no root or destination authority.
    ///
    /// # Panics
    /// Panics if the supplied storage cannot hold this unchanged source.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
    ) -> PreparedMapUpdateCandidateSemanticWorkspace {
        self.into_custody(storage)
    }
}

impl<C: PinCustody> RegionSetDetachHybridCurrentIn<C> {
    fn into_custody(
        self,
        storage: PreparedMapUpdateCandidateSemanticWorkspaceStorage<C::Other>,
    ) -> RegionSetDetachHybridCurrentIn<C::Other> {
        let Self {
            hybrid_ordinal,
            node_ordinal,
            position,
            store,
            workspace,
            semantic_roots,
            pending_need,
            entry,
        } = self;
        RegionSetDetachHybridCurrentIn {
            hybrid_ordinal,
            node_ordinal,
            position,
            store,
            workspace: workspace.into_custody(storage),
            semantic_roots,
            pending_need,
            entry,
        }
    }
}

impl<C: PinCustody> RegionSetDetachHybridMaterializerIn<C> {
    fn into_custody(
        self,
        storage: Option<PreparedMapUpdateCandidateSemanticWorkspaceStorage<C::Other>>,
    ) -> RegionSetDetachHybridMaterializerIn<C::Other> {
        let Self {
            order,
            cursor,
            current,
            replacements,
            detached_roots,
            active_writable_slots,
            replacements_applied,
        } = self;
        let current = match (current, storage) {
            (None, None) => None,
            (Some(current), Some(storage)) => Some(current.into_custody(storage)),
            _ => panic!("detach custody storage must match its unchanged source"),
        };
        RegionSetDetachHybridMaterializerIn {
            order,
            cursor,
            current,
            replacements,
            detached_roots,
            active_writable_slots,
            replacements_applied,
        }
    }
}

impl<C: PinCustody> RegionSetFragmentDetachSessionIn<C> {
    pub(super) fn validate_custody(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        validate_semantic_transfer_identity(owner, lease, Some(&self.identity))?;
        if let Some(current) = &self.hybrid.current {
            current.workspace.validate_custody(owner, lease)?;
        }
        Ok(())
    }

    /// Validate, then admit empty storage for the destination side `D`.
    pub(super) fn custody_storage<D: PinCustody>(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<RegionSetFragmentDetachSessionStorage<D>, RegionSetSemanticWorkspaceTransferRejection>
    {
        validate_semantic_transfer_identity(owner, lease, Some(&self.identity))?;
        self.hybrid
            .current
            .as_ref()
            .map(|current| current.workspace.custody_storage::<D>(owner, lease))
            .transpose()
            .map(RegionSetFragmentDetachSessionStorage)
    }

    pub(super) fn into_custody(
        self,
        storage: RegionSetFragmentDetachSessionStorage<C::Other>,
    ) -> RegionSetFragmentDetachSessionIn<C::Other> {
        let Self {
            identity,
            roots,
            traversal,
            hybrid,
            cancellation_maps,
        } = self;
        RegionSetFragmentDetachSessionIn {
            identity,
            roots,
            traversal,
            hybrid: hybrid.into_custody(storage.0),
            cancellation_maps,
        }
    }
}

impl RegionSetFragmentDetachSession {
    /// Admit all conversion storage before consuming any original state.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetFragmentDetachSessionOwnerTransferStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetFragmentDetachSessionOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Convert the unchanged source with its preadmitted buffers.
    ///
    /// # Panics
    /// Panics if source shape differs from the prepared buffers.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: RegionSetFragmentDetachSessionOwnerTransferStorage,
    ) -> RegionSetFragmentDetachSessionTransfer {
        self.into_custody(storage)
    }
}

impl RegionSetFragmentDetachSessionTransfer {
    /// Admit all conversion storage before consuming any original state.
    ///
    /// # Errors
    /// Returns allocation, lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<
        RegionSetFragmentDetachSessionOwnerRestoreStorage,
        RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.custody_storage(owner, lease)
    }

    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns lease, publication or pin refusal without consumption.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        owner: &RegionSetOwner,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        self.validate_custody(owner, lease)
    }

    /// Convert the unchanged source with its preadmitted buffers.
    ///
    /// # Panics
    /// Panics if source shape differs from the prepared buffers.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: RegionSetFragmentDetachSessionOwnerRestoreStorage,
    ) -> RegionSetFragmentDetachSession {
        self.into_custody(storage)
    }
}
