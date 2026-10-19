//! Resident atomic load settlement.

use crate::*;

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl<P: SchedulingPolicy> ProcessImpl<P> {
    pub(crate) fn prepare_selected_code_atomic_load(
        &mut self,
        site: ResidentStatelessBifSite,
        tail: bool,
        owner: ExecutionModuleDispatchBorrow,
        context: selected_atomic_load::AtomicLoadContext,
        inputs: Option<selected_atomic_load::AtomicLoadInputs>,
    ) -> Result<(), InterpError> {
        let selected_atomic_load::AtomicLoadContext {
            service,
            caller,
            code,
        } = context;
        let target = ResidentBifTarget::CodeAtomicLoad;
        if let Some(holder) = self.gates.resident_stateless_bif().as_ref() {
            if holder.resume_ip != self.ip
                || holder.target != target
                || holder.site != site
                || holder.destination != Register::X(0)
                || holder.fail != Label::NO_FAIL
                || holder.tail != tail
                || !holder.owner.same_dispatch_owner(&owner)
                || holder.arguments.len() != 1
                || !holder.code_atomic_load.as_ref().is_some_and(|call| {
                    Arc::ptr_eq(&call.service, &service) && call.caller == caller
                })
            {
                return Err(ResidentStatelessBifFailure::StaleRequest.into());
            }
            if holder.terminal.is_some() {
                return Ok(());
            }
            return Err(InterpError::StatelessBifDispatchRequested {
                request: ResidentStatelessBifRequest {
                    generation: holder.generation,
                    resume_ip: holder.resume_ip,
                    target,
                    site,
                    destination: Register::X(0),
                    fail: Label::NO_FAIL,
                    tail,
                    owner,
                    activated: Box::default(),
                    literal_slots: Box::default(),
                    inline_admission: None,
                    _thread_bound: core::marker::PhantomData,
                },
            });
        }
        let inputs = inputs.ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        let call = selected_atomic_load::AtomicLoadCallOwner::prepare(
            service,
            caller,
            inputs,
            self.x_regs[0],
            self.nil_word,
            code,
        )?;
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(1)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        arguments.push(self.x_regs[0]);
        let result = self.reserve_resident_stateless_bif(
            target,
            site,
            Register::X(0),
            Label::NO_FAIL,
            tail,
            owner,
            arguments,
            Vec::new(),
            Vec::new(),
            None,
        );
        if matches!(
            &result,
            Err(InterpError::StatelessBifDispatchRequested { .. })
        ) {
            self.gates
                .resident_stateless_bif_mut()
                .as_mut()
                .expect("the atomic-load request installs its holder")
                .code_atomic_load = Some(call);
        }
        result
    }

    fn code_atomic_load_call_mut(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<&mut selected_atomic_load::AtomicLoadCall, ResidentStatelessBifFailure> {
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if holder.generation != target.generation
            || holder.target != ResidentBifTarget::CodeAtomicLoad
            || holder.terminal.is_some()
            || holder.arguments.len() != 1
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder
            .code_atomic_load
            .as_deref_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Advance one retained authored input or a budgeted binary-byte window.
    #[doc(hidden)]
    pub fn advance_code_atomic_load_input(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        let budget = usize::try_from(self.fcalls.max(1))
            .unwrap_or(usize::MAX)
            .saturating_mul(32);
        let mut work = 0usize;
        let result = self
            .code_atomic_load_call_mut(target)?
            .advance_input(scope, budget, &mut work);
        self.charge_resident_yielding_reductions(
            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
        );
        result
    }

    /// Whether the exact atomic load has detached its authored batch.
    #[doc(hidden)]
    pub fn code_atomic_load_source_ready(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(self.code_atomic_load_call_mut(target)?.source.is_some())
    }

    /// Whether the exact atomic load retains its bounded source session.
    #[doc(hidden)]
    pub fn code_atomic_load_detach_installed(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(self.code_atomic_load_call_mut(target)?.detach.is_some())
    }

    /// Start immutable detachment while the original input remains inventoried.
    #[doc(hidden)]
    pub fn start_code_atomic_load_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        let call = self.code_atomic_load_call_mut(target)?;
        if call.detach.is_some() || call.source.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let holder = self
            .gates
            .resident_stateless_bif_mut()
            .as_mut()
            .expect("the target remains admitted");
        match scope.start_owned_term_cohort_detach(lease, &holder.arguments) {
            Ok(detach) => {
                holder
                    .code_atomic_load
                    .as_mut()
                    .expect("the target retains its purpose")
                    .detach = Some(detach);
                Ok(Ok(()))
            }
            Err(failure) => Ok(Err(failure)),
        }
    }

    /// Borrow the exact bounded source session for one charged step.
    #[doc(hidden)]
    pub fn with_code_atomic_load_detach_mut<R>(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, ResidentStatelessBifFailure> {
        let detach = self
            .code_atomic_load_call_mut(target)?
            .detach
            .as_mut()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        Ok(use_detach(detach))
    }

    /// Withdraw the ready source session before its existing publication.
    #[doc(hidden)]
    pub fn take_code_atomic_load_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, ResidentStatelessBifFailure> {
        self.code_atomic_load_call_mut(target)?
            .detach
            .take()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)
    }

    /// Retain the exact immutable batch until service submission or error publication.
    #[doc(hidden)]
    pub fn finish_code_atomic_load_detach(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), (ResidentStatelessBifFailure, dreamvm_term::OwnedTermCohort)> {
        let call = match self.code_atomic_load_call_mut(target) {
            Ok(call) => call,
            Err(failure) => return Err((failure, cohort)),
        };
        if call.detach.is_some() || call.source.is_some() || cohort.len() != 1 {
            return Err((ResidentStatelessBifFailure::StaleRequest, cohort));
        }
        call.source = Some(
            cohort
                .into_terms()
                .next()
                .expect("an atomic batch retains its input"),
        );
        Ok(())
    }

    /// Prepare the sole typed service submission or exact Erlang error envelope.
    #[doc(hidden)]
    pub fn prepare_code_atomic_load_completion(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<Option<dreamvm_error::TrapFuture>, ResidentStatelessBifFailure> {
        let count = self.code_atomic_load_call_mut(target)?.inputs.parts.len();
        let work = count
            .saturating_add(2)
            .saturating_mul(count.saturating_add(2))
            .saturating_add(self.code_atomic_load_call_mut(target)?.frame_scan_work());
        self.charge_resident_yielding_reductions(
            u32::try_from(work.div_ceil(32)).unwrap_or(u32::MAX),
        );
        let frame_work = self
            .code_atomic_load_call_mut(target)?
            .prepare_frame_location()?;
        self.charge_resident_yielding_reductions(
            u32::try_from(frame_work.div_ceil(32)).unwrap_or(u32::MAX),
        );
        self.code_atomic_load_call_mut(target)?.prepare_completion()
    }

    /// Withdraw an exact error recipe for the canonical complete-inventory installer.
    #[doc(hidden)]
    pub fn take_code_atomic_load_error_build(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
    ) -> Result<Option<(Vec<OwnedTerm>, PreparedTermBuildPlan)>, ResidentStatelessBifFailure> {
        Ok(self.code_atomic_load_call_mut(target)?.error_build.take())
    }

    /// Restore the same error recipe after a prepublication refusal.
    #[doc(hidden)]
    pub fn restore_code_atomic_load_error_build(
        &mut self,
        target: PreparedResidentStatelessBifTarget,
        recipe: (Vec<OwnedTerm>, PreparedTermBuildPlan),
    ) -> Result<(), ResidentStatelessBifFailure> {
        let call = self.code_atomic_load_call_mut(target)?;
        if call.error_build.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        call.error_build = Some(recipe);
        Ok(())
    }
}
