//! The original remote flag request and its bounded input detachment.

use super::ResidentStatelessBifFailure;
use crate::resident_owner_transfer::{Custody, Flight, Forward, Inverse};
use dreamvm_gc::{ProcessOwnedTermCohortDetachSession, ProcessTermScope};
use dreamvm_term::{
    OwnedTermCohort, RegionSetSemanticWorkspaceTransferRejection, SchedulerTermLease,
};

pub(super) struct RemoteFlagRequest {
    pub(super) target: dreamvm_term::Pid,
    pub(super) requester: dreamvm_term::Pid,
    pub(super) reference: dreamvm_term::Ref,
    pub(super) save_calls: Option<usize>,
}

/// One cold purpose in the existing stateless call holder. The original
/// rootless terminal stays in the holder while its flag/value cohort is detached.
pub(super) struct RemoteFlagInputs {
    pub(super) request: Option<RemoteFlagRequest>,
    pub(super) detach: Option<ProcessOwnedTermCohortDetachSession>,
    pub(super) source: Option<OwnedTermCohort>,
}

pub(super) type RemoteFlagInputsOwner = Box<[RemoteFlagInputs; 1]>;

impl RemoteFlagInputs {
    pub(super) fn prepare(
        request: RemoteFlagRequest,
    ) -> Result<RemoteFlagInputsOwner, (ResidentStatelessBifFailure, RemoteFlagRequest)> {
        let mut storage = Vec::new();
        if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
            return Err((ResidentStatelessBifFailure::HolderAllocation, request));
        }
        storage.push(Self {
            request: Some(request),
            detach: None,
            source: None,
        });
        Ok(storage
            .into_boxed_slice()
            .try_into()
            .unwrap_or_else(|_| unreachable!("the admitted source purpose has one exact slot")))
    }

    pub(super) fn root_count(&self) -> usize {
        self.detach
            .as_ref()
            .map_or(0, ProcessOwnedTermCohortDetachSession::root_count)
    }

    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(&'roots mut dreamvm_term::ExecutionWord),
    ) {
        if let Some(detach) = self.detach.as_mut() {
            detach.visit_roots_mut(visit);
        }
    }
}

impl Drop for RemoteFlagInputs {
    fn drop(&mut self) {
        // The original holder retires this purpose after owner restoration.
        // Each known source is attempted independently under containment.
        super::contain_inline_owned_drop(self.source.take());
        super::contain_inline_owned_drop(self.detach.take());
    }
}

pub(crate) struct RemoteFlagInputsFlight {
    request: Option<RemoteFlagRequest>,
    detach: Flight<Option<ProcessOwnedTermCohortDetachSession>>,
    source: Option<OwnedTermCohort>,
}

impl Custody for RemoteFlagInputs {
    type Flight = RemoteFlagInputsFlight;
    type Forward = Forward<Option<ProcessOwnedTermCohortDetachSession>>;
    type Inverse = Inverse<Option<ProcessOwnedTermCohortDetachSession>>;

    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), RegionSetSemanticWorkspaceTransferRejection> {
        Custody::prepare(&self.detach, scope, lease)
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ProcessOwnedTermCohortDetachSession> as Custody>::prepare_restore(
            &source.detach,
            scope,
            lease,
        )
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ProcessOwnedTermCohortDetachSession> as Custody>::validate_restore(
            &source.detach,
            scope,
            lease,
        )
    }

    fn withdraw(mut self, storage: Self::Forward) -> Self::Flight {
        RemoteFlagInputsFlight {
            request: self.request.take(),
            detach: Custody::withdraw(self.detach.take(), storage),
            source: self.source.take(),
        }
    }

    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        Self {
            request: source.request,
            detach: Custody::restore(source.detach, storage),
            source: source.source,
        }
    }
}
