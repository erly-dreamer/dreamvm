//! Bounded copying of the immutable paid prefix of a selected send.

use super::*;

/// Immutable payload and optional label preparation in the existing detach core.
/// It contains no resident roots. Original input owners and a replaced copy
/// observation stay here until explicit postlease cancellation retirement.
#[doc(hidden)]
pub struct ProcessSelectedOwnedSendPreparation {
    detach: RegionSetFragmentDetachSession,
    core: Box<[ProcessSelectedOwnedSendCore; 1]>,
}

/// Inert custody of the same immutable preparation during owner transfer.
#[doc(hidden)]
pub struct ProcessSelectedOwnedSendPreparationTransfer {
    detach: dreamvm_term::RegionSetFragmentDetachSessionTransfer,
    core: Box<[ProcessSelectedOwnedSendCore; 1]>,
}

pub(super) struct ProcessSelectedOwnedSendCore {
    pub(super) copy: Option<ProcessSelectedSendCopyObservation>,
    pub(super) previous: Option<ProcessSelectedSendCopyObservation>,
}

impl ProcessSelectedOwnedSendPreparation {
    /// Recover the original paid roles after a failed bounded advance.
    /// The lower failed continuation must not resume. Its partial output and
    /// source tables move into the existing postlease cancellation owner.
    /// The old observation stays invalid until a fresh preparation succeeds.
    ///
    /// # Panics
    /// Panics if called after successful finish or source withdrawal.
    #[must_use]
    pub fn into_retry(
        mut self,
    ) -> (
        Vec<OwnedTerm>,
        Option<ProcessSelectedSendCopyObservation>,
        ProcessOwnedTermCohortDetachCancellation,
    ) {
        let sources = self
            .detach
            .take_selected_owned_send_sources()
            .expect("a failed preparation retains its original paid sources");
        let previous = self.core[0].previous.take().map(|mut previous| {
            previous.completed = false;
            previous
        });
        (sources, previous, self.into_cancellation())
    }

    /// Retain the replaced observation after successful source admission.
    /// This consumes no storage and preserves the caller's empty vector seat.
    ///
    /// # Panics
    /// Panics if the original transaction supplies an observation twice.
    pub fn retain_previous_observation(&mut self, previous: ProcessSelectedSendCopyObservation) {
        assert!(
            self.core[0].previous.is_none(),
            "one source observation is replaced"
        );
        self.core[0].previous = Some(previous);
    }

    /// Retain all source owners and partial output for postlease retirement.
    #[must_use]
    pub fn into_cancellation(self) -> ProcessOwnedTermCohortDetachCancellation {
        ProcessOwnedTermCohortDetachCancellation {
            inner: ProcessOwnedTermCohortDetachCancellationInner::SelectedOwnedSend {
                detach: self.detach.into_cancellation(),
                core: self.core,
            },
        }
    }

    /// Qualify the original lower session before withdrawing owner custody.
    ///
    /// # Errors
    /// Returns the existing source-publication or allocation refusal.
    pub fn prepare_owner_transfer_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        scope.prepare_fragment_detach_session_owner_transfer_storage(lease, &self.detach)
    }

    /// Withdraw the same lower session using its preadmitted custody receipt.
    pub fn into_prepared_owner_transfer(
        self,
        storage: dreamvm_term::RegionSetFragmentDetachSessionOwnerTransferStorage,
    ) -> ProcessSelectedOwnedSendPreparationTransfer {
        ProcessSelectedOwnedSendPreparationTransfer {
            detach: self.detach.into_prepared_owner_transfer(storage),
            core: self.core,
        }
    }

    /// Prepare the unchanged inverse before starting owner withdrawal.
    ///
    /// # Errors
    /// Returns the existing source-publication or allocation refusal.
    pub fn prepare_owner_rollback_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        scope.prepare_fragment_detach_session_owner_rollback_storage(lease, &self.detach)
    }
}

impl ProcessSelectedOwnedSendPreparationTransfer {
    /// Qualify this inert session against the restored original process owner.
    ///
    /// # Errors
    /// Returns the existing source-publication or allocation refusal.
    pub fn prepare_owner_restore_storage(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        scope.prepare_fragment_detach_session_owner_restore_storage(lease, &self.detach)
    }

    /// Check restoration without consuming this source or allocating storage.
    ///
    /// # Errors
    /// Returns the existing source-publication refusal.
    pub fn validate_owner_restore(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        scope.validate_fragment_detach_session_owner_restore(lease, &self.detach)
    }

    /// Restore the same lower session through its preadmitted custody receipt.
    pub fn into_prepared_owner_restore(
        self,
        storage: dreamvm_term::RegionSetFragmentDetachSessionOwnerRestoreStorage,
    ) -> ProcessSelectedOwnedSendPreparation {
        ProcessSelectedOwnedSendPreparation {
            detach: self.detach.into_prepared_owner_restore(storage),
            core: self.core,
        }
    }
}

impl ProcessTermScope<'_> {
    /// Admit the actual immutable payload and optional ordinary token label.
    /// Refusal preserves the original ordered source vector. Preparation holds
    /// no literal-area admission and does not expose resident coordinates.
    ///
    /// # Errors
    /// Returns the original paid-role schema, storage or source refusal.
    #[doc(hidden)]
    pub fn start_selected_owned_send_preparation(
        &mut self,
        lease: &SchedulerTermLease,
        roots: &mut Vec<OwnedTerm>,
        purposes: Vec<dreamvm_term::SelectedSendCopyRole>,
    ) -> Result<ProcessSelectedOwnedSendPreparation, ProcessOwnedTermCohortDetachFailure> {
        let mut lower_purposes = Vec::new();
        let mut mapping = Vec::new();
        if roots.len() != purposes.len() {
            return Err(ProcessOwnedTermCohortDetachFailure::RootCardinality {
                expected: roots.len(),
                observed: purposes.len(),
            });
        }
        // This is the paid prefix, never the duplicate ordinary trace roles.
        if !matches!(
            purposes.as_slice(),
            [dreamvm_term::SelectedSendCopyRole::PayloadLitopt]
                | [
                    dreamvm_term::SelectedSendCopyRole::PayloadLitopt,
                    dreamvm_term::SelectedSendCopyRole::Ordinary
                ]
        ) {
            return Err(ProcessOwnedTermCohortDetachFailure::Fragment(
                RegionSetFragmentDetachRejection::OwnerStorageInvariant,
            ));
        }
        lower_purposes
            .try_reserve_exact(purposes.len())
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        mapping
            .try_reserve_exact(purposes.len())
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        lower_purposes.extend_from_slice(&purposes);
        mapping.extend((0..purposes.len()).map(Some));
        let mut storage = Vec::new();
        storage
            .try_reserve_exact(1)
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        if storage.capacity() != 1 {
            return Err(ProcessOwnedTermCohortDetachFailure::Scratch);
        }
        storage.push(ProcessSelectedOwnedSendCore {
            copy: Some(ProcessSelectedSendCopyObservation {
                purposes,
                compound_purposes: Vec::new(),
                mapping,
                observation: None,
                completed: false,
            }),
            previous: None,
        });
        let core = storage
            .into_boxed_slice()
            .try_into()
            .map_err(|_| ProcessOwnedTermCohortDetachFailure::Scratch)?;
        let detach = self
            .region
            .owner()
            .start_selected_owned_send_preparation(lease, roots, lower_purposes)
            .map_err(ProcessOwnedTermCohortDetachFailure::Fragment)?;
        Ok(ProcessSelectedOwnedSendPreparation { detach, core })
    }

    /// Advance the same immutable preparation within the given work allowance.
    #[doc(hidden)]
    pub fn advance_selected_owned_send_preparation_with_budget(
        &mut self,
        lease: &SchedulerTermLease,
        preparation: &mut ProcessSelectedOwnedSendPreparation,
        budget: usize,
    ) -> ProcessOwnedTermCohortDetachStep {
        let mut work_performed = 0usize;
        // Bound zero-work phase changes as well as charged physical steps.
        for _ in 0..budget {
            let step = self
                .region
                .owner()
                .advance_fragment_root_batch_detach(lease, &mut preparation.detach);
            work_performed = work_performed.saturating_add(step.work_performed);
            let result = step
                .result
                .map(|progress| match progress {
                    RegionSetFragmentDetachProgress::Pending => {
                        ProcessOwnedTermCohortDetachProgress::Pending
                    }
                    RegionSetFragmentDetachProgress::Ready => {
                        ProcessOwnedTermCohortDetachProgress::Ready
                    }
                })
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment);
            match result {
                Ok(ProcessOwnedTermCohortDetachProgress::Pending) if work_performed < budget => {}
                result => {
                    return ProcessOwnedTermCohortDetachStep {
                        work_performed,
                        result,
                    };
                }
            }
        }
        ProcessOwnedTermCohortDetachStep {
            work_performed,
            result: Ok(ProcessOwnedTermCohortDetachProgress::Pending),
        }
    }

    /// Finish the prepared paid roles without retiring their original owners.
    /// The caller retains the preparation for postlease cancellation retirement.
    ///
    /// # Errors
    /// Returns the existing lower publication or source refusal.
    #[doc(hidden)]
    pub fn finish_selected_owned_send_preparation(
        &mut self,
        lease: &SchedulerTermLease,
        preparation: &mut ProcessSelectedOwnedSendPreparation,
    ) -> ProcessOwnedTermCohortDetachStep<(Vec<OwnedTerm>, ProcessSelectedSendCopyObservation)>
    {
        let step = self
            .region
            .owner_mut()
            .finish_selected_owned_send_preparation(lease, &mut preparation.detach);
        ProcessOwnedTermCohortDetachStep {
            work_performed: step.work_performed,
            result: step
                .result
                .map(|(outputs, observation)| {
                    let mut copy = preparation.core[0]
                        .copy
                        .take()
                        .expect("the prepared observation publishes once");
                    copy.observation = Some(observation);
                    copy.completed = true;
                    (outputs, copy)
                })
                .map_err(ProcessOwnedTermCohortDetachFailure::Fragment),
        }
    }
}
