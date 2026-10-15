//! The original remote flag invocation and its bounded input detachment.

use super::{ResidentStatelessBifFailure, ResidentStatelessBifInvocation};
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
/// invocation is never repeated while its flag/value cohort is detached.
pub(super) struct RemoteFlagInputs {
    pub(super) request: Option<RemoteFlagRequest>,
    pub(super) invocation: Option<ResidentStatelessBifInvocation>,
    pub(super) detach: Option<ProcessOwnedTermCohortDetachSession>,
    pub(super) source: Option<OwnedTermCohort>,
}

pub(super) type RemoteFlagInputsOwner = Box<[RemoteFlagInputs; 1]>;

impl RemoteFlagInputs {
    pub(super) fn prepare(
        request: RemoteFlagRequest,
        invocation: ResidentStatelessBifInvocation,
    ) -> Result<
        RemoteFlagInputsOwner,
        (
            ResidentStatelessBifFailure,
            RemoteFlagRequest,
            ResidentStatelessBifInvocation,
        ),
    > {
        let mut storage = Vec::new();
        if storage.try_reserve_exact(1).is_err() || storage.capacity() != 1 {
            return Err((
                ResidentStatelessBifFailure::HolderAllocation,
                request,
                invocation,
            ));
        }
        storage.push(Self {
            request: Some(request),
            invocation: Some(invocation),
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
        super::contain_inline_owned_drop(self.invocation.take());
        super::contain_inline_owned_drop(self.source.take());
        super::contain_inline_owned_drop(self.detach.take());
    }
}

pub(crate) struct RemoteFlagInputsFlight {
    request: Option<RemoteFlagRequest>,
    invocation: Flight<Option<ResidentStatelessBifInvocation>>,
    detach: Flight<Option<ProcessOwnedTermCohortDetachSession>>,
    source: Option<OwnedTermCohort>,
}

impl Custody for RemoteFlagInputs {
    type Flight = RemoteFlagInputsFlight;
    type Forward = (
        Forward<Option<ResidentStatelessBifInvocation>>,
        Forward<Option<ProcessOwnedTermCohortDetachSession>>,
    );
    type Inverse = (
        Inverse<Option<ResidentStatelessBifInvocation>>,
        Inverse<Option<ProcessOwnedTermCohortDetachSession>>,
    );

    fn prepare(
        &self,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(Self::Forward, Self::Inverse), RegionSetSemanticWorkspaceTransferRejection> {
        let (invocation_forward, invocation_inverse) =
            Custody::prepare(&self.invocation, scope, lease)?;
        let (detach_forward, detach_inverse) = Custody::prepare(&self.detach, scope, lease)?;
        Ok((
            (invocation_forward, detach_forward),
            (invocation_inverse, detach_inverse),
        ))
    }

    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<Self::Inverse, RegionSetSemanticWorkspaceTransferRejection> {
        Ok((
            <Option<ResidentStatelessBifInvocation> as Custody>::prepare_restore(
                &source.invocation,
                scope,
                lease,
            )?,
            <Option<ProcessOwnedTermCohortDetachSession> as Custody>::prepare_restore(
                &source.detach,
                scope,
                lease,
            )?,
        ))
    }

    fn validate_restore(
        source: &Self::Flight,
        scope: &mut ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<(), RegionSetSemanticWorkspaceTransferRejection> {
        <Option<ResidentStatelessBifInvocation> as Custody>::validate_restore(
            &source.invocation,
            scope,
            lease,
        )?;
        <Option<ProcessOwnedTermCohortDetachSession> as Custody>::validate_restore(
            &source.detach,
            scope,
            lease,
        )
    }

    fn withdraw(mut self, (invocation_storage, detach_storage): Self::Forward) -> Self::Flight {
        RemoteFlagInputsFlight {
            request: self.request.take(),
            invocation: Custody::withdraw(self.invocation.take(), invocation_storage),
            detach: Custody::withdraw(self.detach.take(), detach_storage),
            source: self.source.take(),
        }
    }

    fn restore(source: Self::Flight, (invocation_storage, detach_storage): Self::Inverse) -> Self {
        Self {
            request: source.request,
            invocation: Custody::restore(source.invocation, invocation_storage),
            detach: Custody::restore(source.detach, detach_storage),
            source: source.source,
        }
    }
}
