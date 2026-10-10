//! Retained callback preparation for selected Rustler process purposes.

use super::*;

/// Retained state for one admitted Rustler call. Only the detach stage lends
/// resident words; documents, callback outcomes and terminal plans retain
/// detached semantic owners through destination allocation retries.
pub(super) struct ResidentRustlerCallHolder {
    generation: core::num::NonZeroU64,
    bif: dreamvm_process::ProcessBifIndex,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    selected: dreamvm_process::process_bif::SelectedRustlerCall,
    capability: dreamvm_resources::LoadedResourceCallCapability,
    // Original detached roles keep magic-reference payloads alive through
    // document projection, callback execution, and terminal installation.
    argument_sources: Vec<OwnedTerm>,
    stage: ResidentRustlerCallStage,
}

// Keep the move-only detach transaction inline across stage changes, without a
// new allocation refusal after callback effects or during retry restoration.
#[allow(clippy::large_enum_variant)]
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
    DirtySeatWaiting {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        receiver: std::sync::mpsc::Receiver<dreamvm_resources::runtime_metrics::DirtyWorkScope>,
    },
    DirtySeatReady {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        work: dreamvm_resources::runtime_metrics::DirtyWorkScope,
    },
    DirtySeatDeferred {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        work: dreamvm_resources::runtime_metrics::DirtyWorkScope,
    },
    CallbackRunning,
    DirtyWaiting {
        receiver: std::sync::mpsc::Receiver<Option<ResidentRustlerCallCompletion>>,
    },
    CallbackComplete {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        outcome: dreamvm_bif_traits::NifCallOutcome,
        effects: std::collections::VecDeque<ResidentNifInitEffect>,
    },
    Terminal {
        raises: bool,
        reason_code: u8,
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
        self.bif == call.bif
            && self.resume_ip == call.resume_ip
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
        if self.resident_rustler_call.is_some() || selected.arity as usize != call.argument_count {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let generation = self
            .next_resident_stateless_bif_generation
            .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?;
        self.next_resident_stateless_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.resident_rustler_call = Some(ResidentRustlerCallHolder {
            generation,
            bif: call.bif,
            resume_ip: call.resume_ip,
            owner: call.owner.shared_dispatch_borrow(),
            selected,
            capability,
            argument_sources: Vec::new(),
            stage: if call.argument_count == 0 {
                ResidentRustlerCallStage::CallbackReady {
                    arguments: Vec::new(),
                }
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
    ) -> Result<
        Option<dreamvm_process::process_bif::SelectedRustlerCall>,
        ResidentStatelessBifFailure,
    > {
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
        self.resident_rustler_call
            .as_mut()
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
        Ok(matches!(
            self.resident_rustler_call_mut(call)?.stage,
            ResidentRustlerCallStage::AwaitingDetach | ResidentRustlerCallStage::Detaching(_)
        ))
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
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        ResidentStatelessBifFailure,
    > {
        if !matches!(
            self.resident_rustler_call_mut(call)?.stage,
            ResidentRustlerCallStage::AwaitingDetach
        ) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let mut roots = Vec::new();
        roots
            .try_reserve_exact(call.argument_count)
            .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
        for index in 0..call.argument_count {
            roots.push(self.direct_process_bif_argument_word(call, index)?);
        }
        match scope.start_owned_term_cohort_detach(lease, &roots) {
            Ok(session) => {
                self.resident_rustler_call_mut(call)?.stage =
                    ResidentRustlerCallStage::Detaching(session);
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
        else {
            unreachable!("the exact detach stage is checked before withdrawal")
        };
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

/// Move-only invocation borrowed from one retained Rustler call holder.
/// It contains immutable argument documents, their detached source owners,
/// and the exact resource capability,
/// never a resident word or scheduler term lease.
#[doc(hidden)]
pub struct ResidentRustlerCallInvocation {
    pub generation: core::num::NonZeroU64,
    pub selected: dreamvm_process::process_bif::SelectedRustlerCall,
    pub capability: dreamvm_resources::LoadedResourceCallCapability,
    pub arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
    argument_sources: Vec<OwnedTerm>,
    pub dirty_work: Option<dreamvm_resources::runtime_metrics::DirtyWorkScope>,
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Identify source-document work without withdrawing a callback outcome.
    #[doc(hidden)]
    pub fn resident_rustler_call_needs_documents(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(matches!(
            self.resident_rustler_call_mut(call)?.stage,
            ResidentRustlerCallStage::Detached(_) | ResidentRustlerCallStage::Documents { .. }
        ))
    }

    /// Identify a callback that has not entered its body.
    #[doc(hidden)]
    pub fn resident_rustler_call_callback_ready(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<bool, ResidentStatelessBifFailure> {
        Ok(matches!(
            self.resident_rustler_call_mut(call)?.stage,
            ResidentRustlerCallStage::CallbackReady { .. }
                | ResidentRustlerCallStage::DirtySeatReady { .. }
        ))
    }

    /// Identify an unadmitted dirty callback while its detached sources stay owned.
    #[doc(hidden)]
    pub fn resident_rustler_call_dirty_admission(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<
        Option<(core::num::NonZeroU64, dreamvm_bif_traits::BifSchedule)>,
        ResidentStatelessBifFailure,
    > {
        let holder = self.resident_rustler_call_mut(call)?;
        Ok(
            (matches!(holder.stage, ResidentRustlerCallStage::CallbackReady { .. })
                && holder.selected.schedule != dreamvm_bif_traits::BifSchedule::Normal)
                .then_some((holder.generation, holder.selected.schedule)),
        )
    }

    /// Withdraw only an unstarted deferred seat, retaining its original sources.
    #[doc(hidden)]
    pub fn take_resident_rustler_call_deferred_seat(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<
        Option<(
            core::num::NonZeroU64,
            dreamvm_resources::runtime_metrics::DirtyWorkScope,
        )>,
        ResidentStatelessBifFailure,
    > {
        let holder = self.resident_rustler_call_mut(call)?;
        if !matches!(
            holder.stage,
            ResidentRustlerCallStage::DirtySeatDeferred { .. }
        ) {
            return Ok(None);
        }
        let ResidentRustlerCallStage::DirtySeatDeferred { arguments, work } =
            core::mem::replace(&mut holder.stage, ResidentRustlerCallStage::CallbackRunning)
        else {
            unreachable!()
        };
        holder.stage = ResidentRustlerCallStage::CallbackReady { arguments };
        Ok(Some((holder.generation, work)))
    }

    /// Retain the exact dirty seat receipt without withdrawing callback sources.
    #[doc(hidden)]
    pub fn retain_resident_rustler_call_seat(
        &mut self,
        call: &ResidentProcessBifCall,
        generation: core::num::NonZeroU64,
        receipt: Result<
            dreamvm_resources::runtime_metrics::DirtyWorkScope,
            std::sync::mpsc::Receiver<dreamvm_resources::runtime_metrics::DirtyWorkScope>,
        >,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if holder.generation != generation
            || !matches!(holder.stage, ResidentRustlerCallStage::CallbackReady { .. })
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let ResidentRustlerCallStage::CallbackReady { arguments } =
            core::mem::replace(&mut holder.stage, ResidentRustlerCallStage::CallbackRunning)
        else {
            unreachable!()
        };
        holder.stage = match receipt {
            Ok(work) => ResidentRustlerCallStage::DirtySeatReady { arguments, work },
            Err(receiver) => ResidentRustlerCallStage::DirtySeatWaiting {
                arguments,
                receiver,
            },
        };
        Ok(())
    }

    /// Advance one bounded source-document slice without repeating the callback.
    #[doc(hidden)]
    pub fn advance_resident_rustler_call_documents(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<(bool, usize), (ResidentStatelessBifFailure, usize)> {
        use dreamvm_bif_traits::{
            NifLoadTermDocumentCapacityRequest as Capacity,
            NifLoadTermDocumentProgress as Progress,
            NifLoadTermDocumentRejection as DocumentRejection,
            NifLoadTermDocumentSessionRejection as Rejection,
        };
        let holder = self
            .resident_rustler_call_mut(call)
            .map_err(|failure| (failure, 0))?;
        if let ResidentRustlerCallStage::Detached(cohort) = &holder.stage {
            let count = cohort.len();
            holder
                .argument_sources
                .try_reserve_exact(count)
                .map_err(|_| (ResidentStatelessBifFailure::HolderAllocation, 0))?;
            let mut sources = std::collections::VecDeque::new();
            let mut arguments = Vec::new();
            sources
                .try_reserve_exact(count)
                .map_err(|_| (ResidentStatelessBifFailure::HolderAllocation, 0))?;
            arguments
                .try_reserve_exact(count)
                .map_err(|_| (ResidentStatelessBifFailure::HolderAllocation, 0))?;
            let ResidentRustlerCallStage::Detached(cohort) =
                core::mem::replace(&mut holder.stage, ResidentRustlerCallStage::CallbackRunning)
            else {
                unreachable!("the exact source cohort is checked before transfer")
            };
            sources.extend(cohort.into_terms());
            holder.stage = ResidentRustlerCallStage::Documents {
                sources,
                session: None,
                arguments,
            };
            return Ok((false, 0));
        }
        if matches!(holder.stage, ResidentRustlerCallStage::CallbackReady { .. }) {
            return Ok((true, 0));
        }
        let ResidentRustlerCallStage::Documents {
            sources,
            session,
            arguments,
        } = &mut holder.stage
        else {
            return Err((ResidentStatelessBifFailure::StaleRequest, 0));
        };
        if session.is_none() {
            match sources.pop_front() {
                Some(source) => *session = Some(OwnedTermDocumentSession::new(source)),
                None => {
                    if arguments.len() != holder.selected.arity as usize {
                        return Err((ResidentStatelessBifFailure::StaleRequest, 0));
                    }
                    let arguments = core::mem::take(arguments);
                    holder.stage = ResidentRustlerCallStage::CallbackReady { arguments };
                    return Ok((true, 0));
                }
            }
        }
        let active = session
            .take()
            .expect("a document slice retains its exact source session");
        match active.resume(64) {
            Progress::Pending {
                session: active,
                work_charged,
            } => {
                *session = Some(active);
                Ok((false, work_charged))
            }
            Progress::NeedCapacity {
                session: active,
                request,
                work_charged,
            } => match request {
                Capacity::CursorWork(required) => match active.reserve_cursor_capacity(required) {
                    Ok(active) => {
                        *session = Some(active);
                        Ok((false, work_charged))
                    }
                    Err(failure) => {
                        *session = Some(failure.session);
                        Err((ResidentStatelessBifFailure::HolderAllocation, work_charged))
                    }
                },
                Capacity::DocumentWork(_) => {
                    *session = Some(active);
                    Err((ResidentStatelessBifFailure::HolderAllocation, work_charged))
                }
            },
            Progress::Ready {
                source,
                document,
                work_charged,
            } => {
                let node = document.root();
                // Argument storage is admitted before withdrawing the cohort.
                arguments.push(std::sync::Arc::new(
                    dreamvm_bif_traits::NifCallTermDocument::Bounded {
                        document: std::sync::Arc::new(document),
                        node,
                    },
                ));
                holder.argument_sources.push(source);
                Ok((false, work_charged))
            }
            Progress::Failed {
                source,
                rejection,
                work_charged,
            } => {
                // Restore the source to its already admitted seat before rejection.
                sources.push_front(source);
                let failure = match rejection {
                    Rejection::Storage | Rejection::Document(DocumentRejection::Storage) => {
                        ResidentStatelessBifFailure::HolderAllocation
                    }
                    _ => ResidentStatelessBifFailure::Dispatch,
                };
                Err((failure, work_charged))
            }
        }
    }

    /// Withdraw exactly one callback; replay cannot enter its body again.
    #[doc(hidden)]
    pub fn take_resident_rustler_call_invocation(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<ResidentRustlerCallInvocation, ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if !matches!(
            holder.stage,
            ResidentRustlerCallStage::CallbackReady { .. }
                | ResidentRustlerCallStage::DirtySeatReady { .. }
        ) {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        let (arguments, dirty_work) = match core::mem::replace(
            &mut holder.stage,
            ResidentRustlerCallStage::CallbackRunning,
        ) {
            ResidentRustlerCallStage::CallbackReady { arguments } => (arguments, None),
            ResidentRustlerCallStage::DirtySeatReady { arguments, work } => (arguments, Some(work)),
            _ => unreachable!("the callback phase is checked before withdrawal"),
        };
        Ok(ResidentRustlerCallInvocation {
            generation: holder.generation,
            selected: holder.selected,
            capability: holder.capability.clone(),
            arguments,
            argument_sources: core::mem::take(&mut holder.argument_sources),
            dirty_work,
        })
    }

    /// Retain the actual callback outcome and staged sends before any result build.
    #[doc(hidden)]
    pub fn finish_resident_rustler_call_invocation(
        &mut self,
        call: &ResidentProcessBifCall,
        invocation: ResidentRustlerCallInvocation,
        outcome: dreamvm_bif_traits::NifCallOutcome,
        effects: Vec<ResidentNifInitEffect>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if !matches!(holder.stage, ResidentRustlerCallStage::CallbackRunning)
            || invocation.generation != holder.generation
            || invocation.arguments.len() != holder.selected.arity as usize
            || invocation.argument_sources.len() != holder.selected.arity as usize
            || invocation.selected.callback as usize != holder.selected.callback as usize
            || invocation.selected.schedule != holder.selected.schedule
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.argument_sources = invocation.argument_sources;
        holder.stage = ResidentRustlerCallStage::CallbackComplete {
            arguments: invocation.arguments,
            outcome,
            effects: effects.into(),
        };
        Ok(())
    }
}

/// Detached result of the once-only Rustler worker body.
/// The invocation retains original argument owners alongside their semantic
/// documents until the caller installs its terminal or retires the receipt.
#[doc(hidden)]
pub enum ResidentRustlerCallCompletion {
    Callback {
        invocation: ResidentRustlerCallInvocation,
        outcome: dreamvm_bif_traits::NifCallOutcome,
    },
    WorkerEntrySeatDeferred {
        invocation: ResidentRustlerCallInvocation,
        work: dreamvm_resources::runtime_metrics::DirtyWorkScope,
    },
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Retire an exact call whose worker admission fails before the body runs.
    #[doc(hidden)]
    pub fn retire_unadmitted_resident_rustler_call(
        &mut self,
        call: &ResidentProcessBifCall,
        generation: core::num::NonZeroU64,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if holder.generation != generation
            || !matches!(
                holder.stage,
                ResidentRustlerCallStage::CallbackRunning
                    | ResidentRustlerCallStage::CallbackReady { .. }
            )
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        // Authored arguments remain in the existing execution root inventory
        // until the catchable exception terminal is admitted.
        drop(self.resident_rustler_call.take());
        Ok(())
    }

    /// Retain the sole worker receipt before its future parks this call.
    #[doc(hidden)]
    pub fn install_resident_rustler_call_worker(
        &mut self,
        call: &ResidentProcessBifCall,
        generation: core::num::NonZeroU64,
        receiver: std::sync::mpsc::Receiver<Option<ResidentRustlerCallCompletion>>,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if holder.generation != generation
            || !matches!(holder.stage, ResidentRustlerCallStage::CallbackRunning)
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.stage = ResidentRustlerCallStage::DirtyWaiting { receiver };
        Ok(())
    }

    /// Restore only the worker receipt belonging to this exact parked call.
    #[doc(hidden)]
    pub fn restore_parked_rustler_call(
        &mut self,
        request: dreamvm_error::RustlerCallResumeRequest,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let parked = self
            .parked_direct_process_bif_trap
            .as_ref()
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if parked.stage != ParkedResidentProcessBifTrapStage::Awaiting {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        self.validate_direct_process_bif_call(&parked.call)?;
        let holder = self
            .resident_rustler_call
            .as_mut()
            .filter(|holder| {
                holder.generation == request.generation() && holder.matches(&parked.call)
            })
            .ok_or(ResidentStatelessBifFailure::StaleRequest)?;
        if let ResidentRustlerCallStage::DirtySeatWaiting { receiver, .. } = &holder.stage {
            let work = receiver
                .try_recv()
                .map_err(|_| ResidentStatelessBifFailure::Dispatch)?;
            let ResidentRustlerCallStage::DirtySeatWaiting { arguments, .. } =
                core::mem::replace(&mut holder.stage, ResidentRustlerCallStage::CallbackRunning)
            else {
                unreachable!()
            };
            holder.stage = ResidentRustlerCallStage::DirtySeatReady { arguments, work };
            self.parked_direct_process_bif_trap
                .as_mut()
                .expect("a validated seat receipt retains its parked call")
                .stage = ParkedResidentProcessBifTrapStage::RustlerReady;
            return Ok(());
        }
        let ResidentRustlerCallStage::DirtyWaiting { receiver } = &holder.stage else {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        };
        let completion = receiver
            .try_recv()
            .map_err(|_| ResidentStatelessBifFailure::Dispatch)?
            .ok_or(ResidentStatelessBifFailure::Dispatch)?;
        let (invocation, outcome) = match completion {
            ResidentRustlerCallCompletion::Callback {
                invocation,
                outcome,
            } => (invocation, Ok(outcome)),
            ResidentRustlerCallCompletion::WorkerEntrySeatDeferred { invocation, work } => {
                (invocation, Err(work))
            }
        };
        if invocation.generation != holder.generation
            || invocation.arguments.len() != holder.selected.arity as usize
            || invocation.argument_sources.len() != holder.selected.arity as usize
            || invocation.selected.callback as usize != holder.selected.callback as usize
            || invocation.selected.schedule != holder.selected.schedule
            || !invocation
                .capability
                .identity_domain()
                .same_vm(holder.capability.identity_domain())
        {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        holder.argument_sources = invocation.argument_sources;
        holder.stage = match outcome {
            Ok(outcome) => ResidentRustlerCallStage::CallbackComplete {
                arguments: invocation.arguments,
                outcome,
                effects: std::collections::VecDeque::new(),
            },
            Err(work) => ResidentRustlerCallStage::DirtySeatDeferred {
                arguments: invocation.arguments,
                work,
            },
        };
        self.parked_direct_process_bif_trap
            .as_mut()
            .expect("a validated Rustler receipt retains its parked call")
            .stage = ParkedResidentProcessBifTrapStage::RustlerReady;
        Ok(())
    }

    /// Validate the restored Rustler purpose before republishing its caller.
    #[doc(hidden)]
    pub fn finish_parked_rustler_call_resume(&self) -> bool {
        let Some(parked) = self.parked_direct_process_bif_trap.as_ref() else {
            return false;
        };
        parked.stage == ParkedResidentProcessBifTrapStage::RustlerReady
            && self.resident_rustler_call.as_ref().is_some_and(|holder| {
                holder.matches(&parked.call)
                    && matches!(
                        holder.stage,
                        ResidentRustlerCallStage::CallbackComplete { .. }
                            | ResidentRustlerCallStage::DirtySeatReady { .. }
                            | ResidentRustlerCallStage::DirtySeatDeferred { .. }
                    )
            })
    }

    /// Retire a failed worker receipt while its original inputs remain roots.
    #[doc(hidden)]
    pub fn retire_failed_parked_rustler_call(&mut self) {
        let Some(parked) = self.parked_direct_process_bif_trap.as_ref() else {
            return;
        };
        if self
            .resident_rustler_call
            .as_ref()
            .is_some_and(|holder| holder.matches(&parked.call))
        {
            drop(self.resident_rustler_call.take());
        }
    }
}

impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Seal an actual callback terminal once and retain its source roles across installs.
    #[doc(hidden)]
    pub fn prepare_resident_rustler_terminal(
        &mut self,
        call: &ResidentProcessBifCall,
        module: &'static str,
        function: &'static str,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        if matches!(holder.stage, ResidentRustlerCallStage::Terminal { .. }) {
            return Ok(());
        }
        let ResidentRustlerCallStage::CallbackComplete {
            arguments,
            outcome,
            effects,
        } = &holder.stage
        else {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        };
        if !effects.is_empty() {
            return Err(ResidentStatelessBifFailure::Dispatch);
        }
        use dreamvm_bif_traits::{NifCallOutcome as Outcome, NifCallTermDocument as Document};
        let (document, raises, reason_code) = match outcome {
            Outcome::Return(document) => (document.clone(), false, 0),
            outcome => {
                let (reason, code) = match outcome {
                    Outcome::Raise(reason) => (reason.clone(), 0),
                    Outcome::BadArg => (
                        std::sync::Arc::new(Document::Atom(erly_symbols::Atom::known("badarg"))),
                        3,
                    ),
                    Outcome::Panicked => (
                        std::sync::Arc::new(Document::Atom(erly_symbols::Atom::known(
                            "nif_panicked",
                        ))),
                        0,
                    ),
                    Outcome::Return(_) => unreachable!("returns use the first terminal branch"),
                };
                let mut args = Vec::new();
                args.try_reserve_exact(arguments.len())
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                args.extend(arguments.iter().cloned());
                let mut roles = Vec::new();
                roles
                    .try_reserve_exact(4)
                    .map_err(|_| ResidentStatelessBifFailure::HolderAllocation)?;
                roles.push(reason);
                roles.push(std::sync::Arc::new(Document::Atom(
                    erly_symbols::Atom::known(module),
                )));
                roles.push(std::sync::Arc::new(Document::Atom(
                    erly_symbols::Atom::known(function),
                )));
                roles.push(std::sync::Arc::new(Document::flat_list(
                    args,
                    std::sync::Arc::new(Document::Nil),
                )));
                (std::sync::Arc::new(Document::Tuple(roles)), true, code)
            }
        };
        let recipe =
            dreamvm_nif::SelectedEncodeRecipe::try_from_borrowed(&document).map_err(|failure| {
                let (owned, rejection, incident) = failure.into_parts();
                drop(owned);
                let resource = incident.is_none()
                    && matches!(
                        rejection,
                        Some(dreamvm_nif::SelectedEncodeRejection::Storage)
                            | Some(dreamvm_nif::SelectedEncodeRejection::Plan(
                                dreamvm_term::RegionSetTermBuildRejection::Allocation
                                    | dreamvm_term::RegionSetTermBuildRejection::Capacity
                            ))
                    );
                drop(incident);
                if resource {
                    ResidentStatelessBifFailure::HolderAllocation
                } else {
                    ResidentStatelessBifFailure::Dispatch
                }
            })?;
        let (owned, plan) = recipe.into_parts();
        holder.stage = ResidentRustlerCallStage::Terminal {
            raises,
            reason_code,
            owned: Some(owned),
            plan: Some(plan),
        };
        Ok(())
    }

    /// Withdraw only a sealed terminal packet while the complete inventory installs it.
    #[doc(hidden)]
    pub fn take_resident_rustler_terminal_plan(
        &mut self,
        call: &ResidentProcessBifCall,
    ) -> Result<(bool, u8, Vec<OwnedTerm>, PreparedTermBuildPlan), ResidentStatelessBifFailure>
    {
        let holder = self.resident_rustler_call_mut(call)?;
        let ResidentRustlerCallStage::Terminal {
            raises,
            reason_code,
            owned,
            plan,
        } = &mut holder.stage
        else {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        };
        if owned.is_none() || plan.is_none() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        Ok((
            *raises,
            *reason_code,
            owned.take().unwrap(),
            plan.take().unwrap(),
        ))
    }

    /// Restore a refused destination packet without replaying the callback.
    #[doc(hidden)]
    pub fn restore_resident_rustler_terminal_plan(
        &mut self,
        call: &ResidentProcessBifCall,
        sources: Vec<OwnedTerm>,
        recipe: PreparedTermBuildPlan,
    ) -> Result<(), ResidentStatelessBifFailure> {
        let holder = self.resident_rustler_call_mut(call)?;
        let ResidentRustlerCallStage::Terminal { owned, plan, .. } = &mut holder.stage else {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        };
        if owned.is_some() || plan.is_some() {
            return Err(ResidentStatelessBifFailure::StaleRequest);
        }
        *owned = Some(sources);
        *plan = Some(recipe);
        Ok(())
    }

    /// Retire the exact installed terminal packet after its terminal advances.
    #[doc(hidden)]
    pub fn retire_installed_resident_rustler_terminal(&mut self) {
        debug_assert!(matches!(
            self.resident_rustler_call
                .as_ref()
                .map(|holder| &holder.stage),
            Some(ResidentRustlerCallStage::Terminal {
                owned: None,
                plan: None,
                ..
            })
        ));
        drop(self.resident_rustler_call.take());
    }
}

use crate::resident_owner_transfer::Custody as _;

pub(crate) struct ResidentRustlerCallHolderOwnerFlight {
    generation: core::num::NonZeroU64,
    bif: dreamvm_process::ProcessBifIndex,
    resume_ip: usize,
    owner: ExecutionModuleDispatchBorrow,
    selected: dreamvm_process::process_bif::SelectedRustlerCall,
    capability: dreamvm_resources::LoadedResourceCallCapability,
    argument_sources: Vec<OwnedTerm>,
    stage: crate::resident_owner_transfer::Flight<ResidentRustlerCallStage>,
}
impl crate::resident_owner_transfer::Custody for ResidentRustlerCallHolder {
    type Flight = ResidentRustlerCallHolderOwnerFlight;
    type Forward = (crate::resident_owner_transfer::Forward<ResidentRustlerCallStage>,);
    type Inverse = (crate::resident_owner_transfer::Inverse<ResidentRustlerCallStage>,);
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        let (stage__forward, stage__inverse) = self.stage.prepare(scope, lease)?;
        Ok(((stage__forward,), (stage__inverse,)))
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        let stage__storage =
            <ResidentRustlerCallStage as crate::resident_owner_transfer::Custody>::prepare_restore(
                &source.stage,
                scope,
                lease,
            )?;
        Ok((stage__storage,))
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        <ResidentRustlerCallStage as crate::resident_owner_transfer::Custody>::validate_restore(
            &source.stage,
            scope,
            lease,
        )?;
        Ok(())
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        let (stage__storage,) = storage;
        let ResidentRustlerCallHolder {
            generation,
            bif,
            resume_ip,
            owner,
            selected,
            capability,
            argument_sources,
            stage,
        } = self;
        ResidentRustlerCallHolderOwnerFlight {
            generation,
            bif,
            resume_ip,
            owner,
            selected,
            capability,
            argument_sources,
            stage: stage.withdraw(stage__storage),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        let (stage__storage,) = storage;
        let ResidentRustlerCallHolderOwnerFlight {
            generation,
            bif,
            resume_ip,
            owner,
            selected,
            capability,
            argument_sources,
            stage,
        } = source;
        ResidentRustlerCallHolder {
            generation,
            bif,
            resume_ip,
            owner,
            selected,
            capability,
            argument_sources,
            stage: <ResidentRustlerCallStage as crate::resident_owner_transfer::Custody>::restore(
                stage,
                stage__storage,
            ),
        }
    }
}

pub(crate) enum ResidentRustlerCallStageOwnerFlight {
    AwaitingDetach,
    Detaching(
        crate::resident_owner_transfer::Flight<dreamvm_gc::ProcessOwnedTermCohortDetachSession>,
    ),
    Detached(dreamvm_term::OwnedTermCohort),
    Documents {
        sources: std::collections::VecDeque<OwnedTerm>,
        session: Option<OwnedTermDocumentSession>,
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
    },
    CallbackReady {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
    },
    DirtySeatWaiting {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        receiver: std::sync::mpsc::Receiver<dreamvm_resources::runtime_metrics::DirtyWorkScope>,
    },
    DirtySeatReady {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        work: dreamvm_resources::runtime_metrics::DirtyWorkScope,
    },
    DirtySeatDeferred {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        work: dreamvm_resources::runtime_metrics::DirtyWorkScope,
    },
    CallbackRunning,
    DirtyWaiting {
        receiver: std::sync::mpsc::Receiver<Option<ResidentRustlerCallCompletion>>,
    },
    CallbackComplete {
        arguments: Vec<std::sync::Arc<dreamvm_bif_traits::NifCallTermDocument>>,
        outcome: dreamvm_bif_traits::NifCallOutcome,
        effects: std::collections::VecDeque<ResidentNifInitEffect>,
    },
    Terminal {
        raises: bool,
        reason_code: u8,
        owned: Option<Vec<OwnedTerm>>,
        plan: crate::resident_owner_transfer::Flight<Option<PreparedTermBuildPlan>>,
    },
}
pub(crate) enum ResidentRustlerCallStageOwnerForwardStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Forward<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Detached {},
    Documents {},
    CallbackReady {},
    DirtySeatWaiting {},
    DirtySeatReady {},
    DirtySeatDeferred {},
    CallbackRunning {},
    DirtyWaiting {},
    CallbackComplete {},
    Terminal {
        plan: crate::resident_owner_transfer::Forward<Option<PreparedTermBuildPlan>>,
    },
}
pub(crate) enum ResidentRustlerCallStageOwnerInverseStorage {
    AwaitingDetach {},
    Detaching {
        f0: crate::resident_owner_transfer::Inverse<
            dreamvm_gc::ProcessOwnedTermCohortDetachSession,
        >,
    },
    Detached {},
    Documents {},
    CallbackReady {},
    DirtySeatWaiting {},
    DirtySeatReady {},
    DirtySeatDeferred {},
    CallbackRunning {},
    DirtyWaiting {},
    CallbackComplete {},
    Terminal {
        plan: crate::resident_owner_transfer::Inverse<Option<PreparedTermBuildPlan>>,
    },
}
impl crate::resident_owner_transfer::Custody for ResidentRustlerCallStage {
    type Flight = ResidentRustlerCallStageOwnerFlight;
    type Forward = ResidentRustlerCallStageOwnerForwardStorage;
    type Inverse = ResidentRustlerCallStageOwnerInverseStorage;
    fn prepare(
        &self,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        (Self::Forward, Self::Inverse),
        dreamvm_term::RegionSetSemanticWorkspaceTransferRejection,
    > {
        match self {
            ResidentRustlerCallStage::AwaitingDetach => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::AwaitingDetach {},
                ResidentRustlerCallStageOwnerInverseStorage::AwaitingDetach {},
            )),
            ResidentRustlerCallStage::Detaching(f0) => {
                let (f0__forward, f0__inverse) = f0.prepare(scope, lease)?;
                Ok((
                    ResidentRustlerCallStageOwnerForwardStorage::Detaching { f0: f0__forward },
                    ResidentRustlerCallStageOwnerInverseStorage::Detaching { f0: f0__inverse },
                ))
            }
            ResidentRustlerCallStage::Detached(_) => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::Detached {},
                ResidentRustlerCallStageOwnerInverseStorage::Detached {},
            )),
            ResidentRustlerCallStage::Documents { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::Documents {},
                ResidentRustlerCallStageOwnerInverseStorage::Documents {},
            )),
            ResidentRustlerCallStage::CallbackReady { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::CallbackReady {},
                ResidentRustlerCallStageOwnerInverseStorage::CallbackReady {},
            )),
            ResidentRustlerCallStage::DirtySeatWaiting { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatWaiting {},
                ResidentRustlerCallStageOwnerInverseStorage::DirtySeatWaiting {},
            )),
            ResidentRustlerCallStage::DirtySeatReady { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatReady {},
                ResidentRustlerCallStageOwnerInverseStorage::DirtySeatReady {},
            )),
            ResidentRustlerCallStage::DirtySeatDeferred { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatDeferred {},
                ResidentRustlerCallStageOwnerInverseStorage::DirtySeatDeferred {},
            )),
            ResidentRustlerCallStage::CallbackRunning => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::CallbackRunning {},
                ResidentRustlerCallStageOwnerInverseStorage::CallbackRunning {},
            )),
            ResidentRustlerCallStage::DirtyWaiting { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::DirtyWaiting {},
                ResidentRustlerCallStageOwnerInverseStorage::DirtyWaiting {},
            )),
            ResidentRustlerCallStage::CallbackComplete { .. } => Ok((
                ResidentRustlerCallStageOwnerForwardStorage::CallbackComplete {},
                ResidentRustlerCallStageOwnerInverseStorage::CallbackComplete {},
            )),
            ResidentRustlerCallStage::Terminal { plan, .. } => {
                let (plan__forward, plan__inverse) = plan.prepare(scope, lease)?;
                Ok((
                    ResidentRustlerCallStageOwnerForwardStorage::Terminal {
                        plan: plan__forward,
                    },
                    ResidentRustlerCallStageOwnerInverseStorage::Terminal {
                        plan: plan__inverse,
                    },
                ))
            }
        }
    }
    fn prepare_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Self::Inverse, dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentRustlerCallStageOwnerFlight::AwaitingDetach => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::AwaitingDetach {})
            }
            ResidentRustlerCallStageOwnerFlight::Detaching(f0) => {
                let f0__storage = <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::prepare_restore(f0, scope, lease)?;
                Ok(ResidentRustlerCallStageOwnerInverseStorage::Detaching { f0: f0__storage })
            }
            ResidentRustlerCallStageOwnerFlight::Detached(_) => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::Detached {})
            }
            ResidentRustlerCallStageOwnerFlight::Documents { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::Documents {})
            }
            ResidentRustlerCallStageOwnerFlight::CallbackReady { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::CallbackReady {})
            }
            ResidentRustlerCallStageOwnerFlight::DirtySeatWaiting { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::DirtySeatWaiting {})
            }
            ResidentRustlerCallStageOwnerFlight::DirtySeatReady { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::DirtySeatReady {})
            }
            ResidentRustlerCallStageOwnerFlight::DirtySeatDeferred { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::DirtySeatDeferred {})
            }
            ResidentRustlerCallStageOwnerFlight::CallbackRunning => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::CallbackRunning {})
            }
            ResidentRustlerCallStageOwnerFlight::DirtyWaiting { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::DirtyWaiting {})
            }
            ResidentRustlerCallStageOwnerFlight::CallbackComplete { .. } => {
                Ok(ResidentRustlerCallStageOwnerInverseStorage::CallbackComplete {})
            }
            ResidentRustlerCallStageOwnerFlight::Terminal { plan, .. } => {
                let plan__storage = <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::prepare_restore(plan, scope, lease)?;
                Ok(ResidentRustlerCallStageOwnerInverseStorage::Terminal {
                    plan: plan__storage,
                })
            }
        }
    }
    fn validate_restore(
        source: &Self::Flight,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<(), dreamvm_term::RegionSetSemanticWorkspaceTransferRejection> {
        match source {
            ResidentRustlerCallStageOwnerFlight::AwaitingDetach => Ok(()),
            ResidentRustlerCallStageOwnerFlight::Detaching(f0) => {
                <dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::validate_restore(f0, scope, lease)?;
                Ok(())
            }
            ResidentRustlerCallStageOwnerFlight::Detached(_) => Ok(()),
            ResidentRustlerCallStageOwnerFlight::Documents { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::CallbackReady { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::DirtySeatWaiting { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::DirtySeatReady { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::DirtySeatDeferred { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::CallbackRunning => Ok(()),
            ResidentRustlerCallStageOwnerFlight::DirtyWaiting { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::CallbackComplete { .. } => Ok(()),
            ResidentRustlerCallStageOwnerFlight::Terminal { plan, .. } => {
                <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::validate_restore(plan, scope, lease)?;
                Ok(())
            }
        }
    }
    fn withdraw(self, storage: Self::Forward) -> Self::Flight {
        match (self, storage) {
            (
                ResidentRustlerCallStage::AwaitingDetach,
                ResidentRustlerCallStageOwnerForwardStorage::AwaitingDetach {},
            ) => ResidentRustlerCallStageOwnerFlight::AwaitingDetach,
            (
                ResidentRustlerCallStage::Detaching(f0),
                ResidentRustlerCallStageOwnerForwardStorage::Detaching { f0: f0__storage },
            ) => ResidentRustlerCallStageOwnerFlight::Detaching(f0.withdraw(f0__storage)),
            (
                ResidentRustlerCallStage::Detached(f0),
                ResidentRustlerCallStageOwnerForwardStorage::Detached {},
            ) => ResidentRustlerCallStageOwnerFlight::Detached(f0),
            (
                ResidentRustlerCallStage::Documents {
                    sources,
                    session,
                    arguments,
                },
                ResidentRustlerCallStageOwnerForwardStorage::Documents {},
            ) => ResidentRustlerCallStageOwnerFlight::Documents {
                sources,
                session,
                arguments,
            },
            (
                ResidentRustlerCallStage::CallbackReady { arguments },
                ResidentRustlerCallStageOwnerForwardStorage::CallbackReady {},
            ) => ResidentRustlerCallStageOwnerFlight::CallbackReady { arguments },
            (
                ResidentRustlerCallStage::DirtySeatWaiting {
                    arguments,
                    receiver,
                },
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatWaiting {},
            ) => ResidentRustlerCallStageOwnerFlight::DirtySeatWaiting {
                arguments,
                receiver,
            },
            (
                ResidentRustlerCallStage::DirtySeatReady { arguments, work },
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatReady {},
            ) => ResidentRustlerCallStageOwnerFlight::DirtySeatReady { arguments, work },
            (
                ResidentRustlerCallStage::DirtySeatDeferred { arguments, work },
                ResidentRustlerCallStageOwnerForwardStorage::DirtySeatDeferred {},
            ) => ResidentRustlerCallStageOwnerFlight::DirtySeatDeferred { arguments, work },
            (
                ResidentRustlerCallStage::CallbackRunning,
                ResidentRustlerCallStageOwnerForwardStorage::CallbackRunning {},
            ) => ResidentRustlerCallStageOwnerFlight::CallbackRunning,
            (
                ResidentRustlerCallStage::DirtyWaiting { receiver },
                ResidentRustlerCallStageOwnerForwardStorage::DirtyWaiting {},
            ) => ResidentRustlerCallStageOwnerFlight::DirtyWaiting { receiver },
            (
                ResidentRustlerCallStage::CallbackComplete {
                    arguments,
                    outcome,
                    effects,
                },
                ResidentRustlerCallStageOwnerForwardStorage::CallbackComplete {},
            ) => ResidentRustlerCallStageOwnerFlight::CallbackComplete {
                arguments,
                outcome,
                effects,
            },
            (
                ResidentRustlerCallStage::Terminal {
                    raises,
                    reason_code,
                    owned,
                    plan,
                },
                ResidentRustlerCallStageOwnerForwardStorage::Terminal {
                    plan: plan__storage,
                },
            ) => ResidentRustlerCallStageOwnerFlight::Terminal {
                raises,
                reason_code,
                owned,
                plan: plan.withdraw(plan__storage),
            },
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
    fn restore(source: Self::Flight, storage: Self::Inverse) -> Self {
        match (source, storage) {
            (ResidentRustlerCallStageOwnerFlight::AwaitingDetach, ResidentRustlerCallStageOwnerInverseStorage::AwaitingDetach {  }) => {
                ResidentRustlerCallStage::AwaitingDetach
            }
            (ResidentRustlerCallStageOwnerFlight::Detaching(f0), ResidentRustlerCallStageOwnerInverseStorage::Detaching { f0: f0__storage }) => {
                ResidentRustlerCallStage::Detaching(<dreamvm_gc::ProcessOwnedTermCohortDetachSession as crate::resident_owner_transfer::Custody>::restore(f0, f0__storage))
            }
            (ResidentRustlerCallStageOwnerFlight::Detached(f0), ResidentRustlerCallStageOwnerInverseStorage::Detached {  }) => {
                ResidentRustlerCallStage::Detached(f0)
            }
            (ResidentRustlerCallStageOwnerFlight::Documents { sources, session, arguments }, ResidentRustlerCallStageOwnerInverseStorage::Documents {  }) => {
                ResidentRustlerCallStage::Documents { sources, session, arguments }
            }
            (ResidentRustlerCallStageOwnerFlight::CallbackReady { arguments }, ResidentRustlerCallStageOwnerInverseStorage::CallbackReady {  }) => {
                ResidentRustlerCallStage::CallbackReady { arguments }
            }
            (ResidentRustlerCallStageOwnerFlight::DirtySeatWaiting { arguments, receiver }, ResidentRustlerCallStageOwnerInverseStorage::DirtySeatWaiting {  }) => {
                ResidentRustlerCallStage::DirtySeatWaiting { arguments, receiver }
            }
            (ResidentRustlerCallStageOwnerFlight::DirtySeatReady { arguments, work }, ResidentRustlerCallStageOwnerInverseStorage::DirtySeatReady {  }) => {
                ResidentRustlerCallStage::DirtySeatReady { arguments, work }
            }
            (ResidentRustlerCallStageOwnerFlight::DirtySeatDeferred { arguments, work }, ResidentRustlerCallStageOwnerInverseStorage::DirtySeatDeferred {  }) => {
                ResidentRustlerCallStage::DirtySeatDeferred { arguments, work }
            }
            (ResidentRustlerCallStageOwnerFlight::CallbackRunning, ResidentRustlerCallStageOwnerInverseStorage::CallbackRunning {  }) => {
                ResidentRustlerCallStage::CallbackRunning
            }
            (ResidentRustlerCallStageOwnerFlight::DirtyWaiting { receiver }, ResidentRustlerCallStageOwnerInverseStorage::DirtyWaiting {  }) => {
                ResidentRustlerCallStage::DirtyWaiting { receiver }
            }
            (ResidentRustlerCallStageOwnerFlight::CallbackComplete { arguments, outcome, effects }, ResidentRustlerCallStageOwnerInverseStorage::CallbackComplete {  }) => {
                ResidentRustlerCallStage::CallbackComplete { arguments, outcome, effects }
            }
            (ResidentRustlerCallStageOwnerFlight::Terminal { raises, reason_code, owned, plan }, ResidentRustlerCallStageOwnerInverseStorage::Terminal { plan: plan__storage }) => {
                ResidentRustlerCallStage::Terminal { raises, reason_code, owned, plan: <Option<PreparedTermBuildPlan> as crate::resident_owner_transfer::Custody>::restore(plan, plan__storage) }
            }
            _ => panic!("custody storage must match its unchanged source stage"),
        }
    }
}
