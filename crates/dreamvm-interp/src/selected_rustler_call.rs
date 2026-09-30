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
