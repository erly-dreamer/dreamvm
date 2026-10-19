//! The original remote flag request and its bounded input detachment.

use super::{PreparedResidentStatelessBifTarget, ResidentStatelessBifFailure};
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
    pub(super) source: Option<std::sync::Arc<OwnedTermCohort>>,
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
    source: Option<std::sync::Arc<OwnedTermCohort>>,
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

impl<P: super::SchedulingPolicy> super::ProcessImpl<P> {
    fn remote_flag_inputs_mut(
        &mut self,
        target: super::PreparedResidentStatelessBifTarget,
    ) -> Result<&mut RemoteFlagInputs, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation || !holder.literals_ready {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder
            .remote_flag
            .as_mut()
            .map(|source| &mut source[0])
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Whether the original call is awaiting bounded flag/value detachment.
    #[doc(hidden)]
    pub fn remote_flag_source_pending(
        &mut self,
        target: super::PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif()
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok(holder
            .remote_flag
            .as_ref()
            .is_some_and(|source| source[0].source.is_none()))
    }
}

impl<P: super::SchedulingPolicy> super::ProcessImpl<P> {
    /// Whether the exact remote flag request retains its bounded source session.
    #[doc(hidden)]
    pub fn remote_flag_detach_installed(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(self.remote_flag_inputs_mut(target)?.detach.is_some())
    }

    /// Start immutable detachment while the original input remains inventoried.
    #[doc(hidden)]
    pub fn start_remote_flag_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        let call = self.remote_flag_inputs_mut(target)?;
        if call.detach.is_some() || call.source.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("the target remains admitted");
        match scope.start_owned_term_cohort_detach(lease, &holder.arguments[1..3]) {
            Ok(detach) => {
                holder
                    .remote_flag
                    .as_mut()
                    .expect("the target retains its purpose")[0]
                    .detach = Some(detach);
                Ok(Ok(()))
            }
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Borrow the exact bounded source session for one charged step.
    #[doc(hidden)]
    pub fn with_remote_flag_detach_mut<R>(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        let detach = self
            .remote_flag_inputs_mut(target)?
            .detach
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    /// Withdraw the ready source session before its existing publication.
    #[doc(hidden)]
    pub fn take_remote_flag_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.remote_flag_inputs_mut(target)?
            .detach
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Retain the exact immutable batch until service submission or error publication.
    #[doc(hidden)]
    pub fn finish_remote_flag_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_term::OwnedTermCohort)> {
        let call = match self.remote_flag_inputs_mut(target) {
            Ok(call) => call,
            Err(failure) => return Err((failure, cohort)),
        };
        if call.detach.is_some() || call.source.is_some() || cohort.len() != 2 {
            return Err((ResidentStatelessBifFailure::StaleRequest, cohort));
        }
        call.source = Some(std::sync::Arc::new(cohort));
        Ok(())
    }
}

impl<P: super::SchedulingPolicy> super::ProcessImpl<P> {
    pub(super) fn retain_remote_flag_inputs(
        &mut self,
        call: &super::ResidentProcessBifCall,
        invocation: super::ResidentStatelessBifInvocation,
        request: RemoteFlagRequest,
    ) -> Result<super::ResidentStatelessBifRequest, ResidentStatelessBifFailure> {
        let target = call
            .materialized_target
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let super::ResidentStatelessBifInvocation::Synchronous {
            terminal,
            retained_pins,
        } = invocation
        else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        let purpose = RemoteFlagInputs::prepare(request).map_err(|(failure, _)| failure)?;
        self.install_resident_stateless_bif_once_terminal(target, terminal, retained_pins)?;
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.remote_flag.is_some() || holder.arguments.len() != 3 {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.remote_flag = Some(purpose);
        Ok(super::ResidentStatelessBifRequest {
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            target: holder.target,
            site: holder.site,
            destination: holder.destination,
            fail: holder.fail,
            tail: holder.tail,
            owner: holder.owner.shared_dispatch_borrow(),
            activated: Box::new([]),
            literal_slots: Box::new([]),
            inline_admission: None,
            _thread_bound: core::marker::PhantomData,
        })
    }

    pub(super) fn take_remote_flag_completion(
        &mut self,
        call: &super::ResidentProcessBifCall,
        owner: &super::ExecutionModuleDispatchBorrow,
    ) -> Result<
        Option<(
            super::ResidentStatelessBifInvocation,
            dreamvm_process::SelectedProcessBifEffect,
        )>,
        ResidentStatelessBifFailure,
    > {
        self.validate_direct_process_bif_invocation(call, owner)?;
        let Some(target) = call.materialized_target else {
            return Ok(None);
        };
        let Some(purpose) = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .and_then(|holder| holder.remote_flag.as_mut())
        else {
            return Ok(None);
        };
        if purpose[0].source.is_none() || purpose[0].detach.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let request = purpose[0]
            .request
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let Some(super::ResidentStatelessBifOnceTerminal::RootlessBuild(plan)) =
            self.take_resident_stateless_bif_once_terminal(target)?
        else {
            return Err(ResidentStatelessBifFailure::Dispatch);
        };
        Ok(Some((
            super::ResidentStatelessBifInvocation::Synchronous {
                terminal: super::ResidentStatelessBifStagedTerminal::ReturnBuild {
                    arguments: super::ResidentBuildArgumentSelection::Explicit(Box::new([])),
                    pins: Box::new([]),
                    plan,
                },
                retained_pins: Vec::new(),
            },
            dreamvm_process::SelectedProcessBifEffect::ProcessFlagRequest {
                target: request.target,
                requester: request.requester,
                reference: request.reference,
                save_calls: request.save_calls,
            },
        )))
    }

    /// Share the original immutable flag/value roles with their issued signal.
    /// The original holder remains the nonfinal anchor through refusal and
    /// caller lease restoration; no source graph is copied.
    #[doc(hidden)]
    pub fn share_remote_flag_source(
        &mut self,
        call: &super::ResidentProcessBifCall,
    ) -> Result<std::sync::Arc<OwnedTermCohort>, ResidentStatelessBifFailure> {
        let target = call
            .materialized_target
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        self.remote_flag_inputs_mut(target)?
            .source
            .as_ref()
            .map(std::sync::Arc::clone)
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }
}

pub(super) fn into_retirement(mut source: RemoteFlagInputsOwner) -> RemoteFlagInputRetirement {
    RemoteFlagInputRetirement {
        source: source[0].source.take(),
        detach: source[0]
            .detach
            .take()
            .map(ProcessOwnedTermCohortDetachSession::into_cancellation),
    }
}

pub struct RemoteFlagInputRetirement {
    source: Option<std::sync::Arc<OwnedTermCohort>>,
    detach: Option<dreamvm_gc::ProcessOwnedTermCohortDetachCancellation>,
}

impl RemoteFlagInputRetirement {
    pub(super) fn retire(self) -> std::thread::Result<()> {
        let source = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(self.source)));
        let detach = self.detach.map_or(Ok(()), |detach| {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| detach.retire())) {
                Ok(result) => result,
                Err(incident) => Err(incident),
            }
        });
        match (source, detach) {
            (Err(first), Err(later)) => {
                super::contain_inline_owned_drop(later);
                Err(first)
            }
            (Err(first), Ok(())) | (Ok(()), Err(first)) => Err(first),
            (Ok(()), Ok(())) => Ok(()),
        }
    }
}
