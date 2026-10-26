//! Owner-transfer storage and restore validation for resumable scope sessions.

use super::*;

impl ProcessTermScope<'_> {
    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(self.region.owner(), lease)
    }

    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(self.region.owner(), lease)
    }

    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(self.region.owner(), lease)
    }

    /// Preadmit exact custody storage while the whole original state stays intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_lexical_semantic_workspace_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedLexicalSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_lexical_semantic_workspace_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedLexicalSemanticWorkspaceTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(self.region.owner(), lease)
    }

    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_map_update_semantic_workspace_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspace,
    ) -> Result<
        dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody against this original heap without consuming it.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_map_update_semantic_workspace_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedMapUpdateCandidateSemanticWorkspaceTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_portable_hash_session_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSession,
    ) -> Result<
        dreamvm_term::RegionSetPortableHashSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_portable_hash_session_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetPortableHashSessionTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSession,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_fragment_detach_session_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSession,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_fragment_detach_session_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_transfer_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_restore_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification or allocation refusal.
    #[doc(hidden)]
    pub fn prepare_get_map_elements_selection_owner_rollback_storage(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatch,
    ) -> Result<
        dreamvm_term::PreparedGetMapElementsSelectionBatchOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        source.prepare_owner_rollback_storage(self.region.owner(), lease)
    }

    /// Qualify exact custody before consuming the complete original state.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_get_map_elements_selection_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        source: &dreamvm_term::PreparedGetMapElementsSelectionBatchTransfer,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        source.validate_owner_restore(self.region.owner(), lease)
    }
}

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSessionOwnerTransferStorage(
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage>,
);

/// Empty nested custody storage, with no roots or heap ownership.
#[doc(hidden)]
pub struct ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage(
    Option<dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage>,
);

impl ProcessOwnedTermCohortDetachSession {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_transfer_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerTransferStorage)
    }

    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_transfer(
        self,
        storage: ProcessOwnedTermCohortDetachSessionOwnerTransferStorage,
    ) -> ProcessOwnedTermCohortDetachSessionTransfer {
        let Self {
            detach,
            roots,
            root_cursor,
            roles,
            compound_roots,
            outputs,
            compound_count,
            copy_literals,
            detach_started,
            publication,
            root_iter,
            role_cursor,
            cohort_preparation,
            prepared_cohort,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_transfer(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        ProcessOwnedTermCohortDetachSessionTransfer {
            detach,
            roots,
            root_cursor,
            roles,
            compound_roots,
            outputs,
            compound_count,
            copy_literals,
            detach_started,
            publication,
            root_iter,
            role_cursor,
            cohort_preparation,
            prepared_cohort,
        }
    }
}

impl ProcessOwnedTermCohortDetachSessionTransfer {
    /// Admit conversion buffers before consuming the unchanged transaction.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_restore_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage)
    }

    /// Convert the unchanged transaction using its admitted buffers.
    ///
    /// # Panics
    /// Panics if the storage does not match the unchanged transaction shape.
    #[doc(hidden)]
    pub fn into_prepared_owner_restore(
        self,
        storage: ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
    ) -> ProcessOwnedTermCohortDetachSession {
        let Self {
            detach,
            roots,
            root_cursor,
            roles,
            compound_roots,
            outputs,
            compound_count,
            copy_literals,
            detach_started,
            publication,
            root_iter,
            role_cursor,
            cohort_preparation,
            prepared_cohort,
        } = self;
        let detach = match (detach, storage.0) {
            (None, None) => None,
            (Some(detach), Some(storage)) => Some(detach.into_prepared_owner_restore(storage)),
            _ => panic!("custody storage must match its unchanged source"),
        };
        ProcessOwnedTermCohortDetachSession {
            detach,
            roots,
            root_cursor,
            roles,
            compound_roots,
            outputs,
            compound_count,
            copy_literals,
            detach_started,
            publication,
            root_iter,
            role_cursor,
            cohort_preparation,
            prepared_cohort,
        }
    }
}

impl ProcessOwnedTermCohortDetachSession {
    /// Admit empty inverse buffers while the complete source remains intact.
    ///
    /// # Errors
    /// Returns canonical allocation or source qualification refusal.
    #[doc(hidden)]
    pub fn prepare_owner_rollback_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        self.detach
            .as_ref()
            .map(|detach| {
                scope.prepare_fragment_detach_session_owner_rollback_storage(lease, detach)
            })
            .transpose()
            .map(ProcessOwnedTermCohortDetachSessionOwnerRestoreStorage)
    }
}

impl ProcessOwnedTermCohortDetachSessionTransfer {
    /// Revalidate exact custody without allocating inverse buffers.
    ///
    /// # Errors
    /// Returns canonical source qualification refusal.
    #[doc(hidden)]
    pub fn validate_owner_restore(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        if let Some(detach) = &self.detach {
            scope.validate_fragment_detach_session_owner_restore(lease, detach)?;
        }
        Ok(())
    }
}

impl ProcessTermScope<'_> {
    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_transfer_storage(
        &mut self,
        lease: &SchedulerTermLease,
        pin: &RegionSetPinnedTerm,
    ) -> Result<
        (
            dreamvm_term::RegionSetPinnedTermOwnerTransferStorage,
            dreamvm_term::RegionSetPinnedTermOwnerRestoreStorage,
        ),
        dreamvm_term::RegionSetPinnedTermTransferRejection,
    > {
        self.region
            .owner()
            .prepare_pinned_term_owner_transfer_storage(lease, pin)
    }

    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn prepare_pinned_term_owner_restore_storage(
        &mut self,
        lease: &SchedulerTermLease,
        flight: &dreamvm_term::RegionSetPinnedTermTransfer,
    ) -> Result<
        dreamvm_term::RegionSetPinnedTermOwnerRestoreStorage,
        dreamvm_term::RegionSetPinnedTermTransferRejection,
    > {
        self.region
            .owner()
            .prepare_pinned_term_owner_restore_storage(lease, flight)
    }

    /// Qualify exact original pin custody for complete resident-owner transfer.
    ///
    /// # Errors
    /// Returns canonical owner, publication or lease refusal without consumption.
    #[doc(hidden)]
    pub fn validate_pinned_term_owner_restore(
        &mut self,
        lease: &SchedulerTermLease,
        flight: &dreamvm_term::RegionSetPinnedTermTransfer,
    ) -> Result<(), dreamvm_term::RegionSetPinnedTermTransferRejection> {
        self.region
            .owner()
            .validate_pinned_term_owner_restore(lease, flight)
    }
}
