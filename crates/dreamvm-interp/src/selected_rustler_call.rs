//! Retained callback preparation for selected Rustler process purposes.

use super::*;

/// Retained state for one admitted Rustler call. Only the detach stage lends
/// resident words; documents, callback outcomes and terminal plans retain
/// detached semantic owners through destination allocation retries.
pub(super) struct ResidentRustlerCallHolder {
    bif: dreamvm_process::ProcessBifIndex,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    selected: dreamvm_process::process_bif::SelectedRustlerCall,
    capability: dreamvm_resources::LoadedResourceCallCapability,
    stage: ResidentRustlerCallStage,
}

pub(super) enum ResidentRustlerCallStage {
    AwaitingDetach,
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    Detached(dreamvm_term::OwnedTermCohort),
    Documents {
        sources: std::collections::VecDeque<OwnedTerm>,
        session: Option<OwnedTermDocumentSession>,
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
    },
    CallbackReady {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
    },
    CallbackRunning,
    CallbackComplete {
        outcome: dreamvm_bif_traits::NifCallOutcome,
        effects: std::collections::VecDeque<ResidentNifInitEffect>,
    },
    Terminal {
        raises: bool,
        owned: Option<Vec<OwnedTerm>>,
        plan: Option<PreparedTermBuildPlan>,
    },
}

impl ResidentRustlerCallHolder {
    pub(super) fn root_count(&self) -> usize {
        match &self.stage {
            ResidentRustlerCallStage::Detaching(session) => session.root_count(),
            _ => 0,
        }
    }

    pub(super) fn visit_roots_mut<'roots>(
        &'roots mut self,
        visit: impl FnMut(&'roots mut ExecutionWord),
    ) {
        if let ResidentRustlerCallStage::Detaching(session) = &mut self.stage {
            session.visit_roots_mut(visit);
        }
    }

    fn matches(&self, call: &ResidentProcessBifCall) -> bool {
        self.bif == call.bif && self.resume_ip == call.resume_ip
            && self.owner.same_activated_generation(&call.owner)
            && self.selected.arity as usize == call.argument_count
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(super) fn prepare_resident_rustler_call(
        &mut self,
        call: &ResidentProcessBifCall,
        current_owner: &ExecutionModuleDispatchBorrow,
        selected: dreamvm_process::process_bif::SelectedRustlerCall,
        capability: dreamvm_resources::LoadedResourceCallCapability,
    ) -> Result<(), ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_invocation(call, current_owner)?;
        if self.resident_rustler_call.is_some()
            || selected.arity as usize != call.argument_count
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.resident_rustler_call = Some(ResidentRustlerCallHolder {
            bif: call.bif,
            resume_ip: call.resume_ip,
            owner: call.owner.shared_dispatch_borrow(),
            selected,
            capability,
            stage: if call.argument_count == 0 {
                ResidentRustlerCallStage::CallbackReady { arguments: Vec::new() }
            } else {
                ResidentRustlerCallStage::AwaitingDetach
            },
        });
        Ok(())
    }

    pub(super) fn replay_resident_rustler_call(
        &self,
        call: &ResidentProcessBifCall,
        current_owner: &ExecutionModuleDispatchBorrow,
    ) -> Result<Option<dreamvm_process::process_bif::SelectedRustlerCall>, ResidentStatelessBifFailure> {
        let Some(holder) = self.resident_rustler_call.as_ref() else {
            return Ok(None);
        };
        self.validate_direct_process_bif_invocation(call, current_owner)?;
        if holder.matches(call) {
            Ok(Some(holder.selected))
        } else {
            Err(ResidentStatelessBifFailure::StaleRequest)
        }
    }
}


impl<P: SchedulingPolicy> ProcessImpl<P> {
    fn resident_rustler_call_mut(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<&mut ResidentRustlerCallHolder, ResidentStatelessBifFailure> {
        self.validate_direct_process_bif_call(call)?;
        self.resident_rustler_call.as_mut()
            .filter(|holder| holder.matches(call))
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Charge only observed callback preparation work through the process policy.
    #[doc(hidden)]
    pub fn charge_selected_rustler_call_work(&mut self, work: usize) {
        self.charge_raw_reductions(u32::try_from(work).unwrap_or(u32::MAX));
    }

    /// Return the issuing IP only after validating the retained call authority.
    #[doc(hidden)]
    pub fn resident_rustler_call_resume_ip(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<usize, ResidentStatelessBifFailure> {
        Ok(self.resident_rustler_call_mut(call)?.resume_ip)
    }

    /// Identify whether this exact call still needs its resident argument cohort.
    #[doc(hidden)]
    pub fn resident_rustler_call_needs_detach(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(matches!(self.resident_rustler_call_mut(call)?.stage,
            ResidentRustlerCallStage::AwaitingDetach | ResidentRustlerCallStage::Detaching(_)))
    }

    /// Inspect the argument detach phase under the withdrawn call authority.
    #[doc(hidden)]
    pub fn resident_rustler_call_detach_installed(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        match self.resident_rustler_call_mut(call)?.stage {
            ResidentRustlerCallStage::AwaitingDetach => Ok(false),
            ResidentRustlerCallStage::Detaching(_) => Ok(true),
            _ => Err(ResidentStatelessBifFailure::StaleRequest),
        }
    }

    /// Start one cohort for every authored argument under the full inventory.
    #[doc(hidden)]
    pub fn start_resident_rustler_call_detach(
        &mut self,
        call: &ResidentProcessBifCall,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>, ResidentStatelessBifFailure> {
        if !matches!(self.resident_rustler_call_mut(call)?.stage, ResidentRustlerCallStage::AwaitingDetach) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let mut roots = Vec::new();
        roots.try_reserve_exact(call.argument_count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        for index in 0..call.argument_count {
            roots.push(self.direct_process_bif_argument_word(call, index)?);
        }
        match scope.start_owned_term_cohort_detach(lease, &roots) {
            Ok(session) => {
                self.resident_rustler_call_mut(call)?.stage = ResidentRustlerCallStage::Detaching(session);
                Ok(Ok(()))
            }
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Loan only the retained session belonging to this withdrawn call.
    #[doc(hidden)]
    pub fn with_resident_rustler_call_detach_mut<R>(
        &mut self,
        call: &ResidentProcessBifCall,
        use_session: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        match &mut self.resident_rustler_call_mut(call)?.stage {
            ResidentRustlerCallStage::Detaching(session) => Ok(use_session(session)),
            _ => Err(ResidentStatelessBifFailure::StaleRequest),
        }
    }

    /// Withdraw a ready session only for its immediate cohort publication.
    #[doc(hidden)]
    pub fn take_resident_rustler_call_detach(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if !matches!(holder.stage, ResidentRustlerCallStage::Detaching(_)) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let ResidentRustlerCallStage::Detaching(session) =
            core::mem::replace(&mut holder.stage, ResidentRustlerCallStage::AwaitingDetach)
        else { unreachable!("the exact detach stage is checked before withdrawal") };
        Ok(session)
    }

    /// Retain the complete detached cohort before document storage admission.
    #[doc(hidden)]
    pub fn finish_resident_rustler_call_detach(
        &mut self,
        call: &ResidentProcessBifCall,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_term::OwnedTermCohort)> {
        let holder = match self.resident_rustler_call_mut(call) {
            Ok(holder) => holder,
            Err(failure) => return Err((failure, cohort)),
        };
        if !matches!(holder.stage, ResidentRustlerCallStage::AwaitingDetach)
            || cohort.len() != holder.selected.arity as usize
        {
            return Err((ResidentStatelessBifFailure::StaleRequest, cohort));
        }
        holder.stage = ResidentRustlerCallStage::Detached(cohort);
        Ok(())
    }
}
