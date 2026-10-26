//! Resident call-trace settlement.

use crate::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SelectedTracePatternDispatch {
    pub(crate) site: ModuleInfoDispatchSite,
    pub(crate) destination_arity: u32,
}

pub(crate) struct SelectedTracePatternPlan {
    pub(crate) session_handle: Option<Arc<dreamvm_trace::registry::SelectedTraceSessionHandle>>,
    pub(crate) subject: SelectedTracePatternSubject,
    pub(crate) source_index: usize,
    pub(crate) source_kind: SelectedTracePatternSourceKind,
    pub(crate) meta_state: Option<(Atom, ExecutionWord)>,
    pub(crate) meta_admission: Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
    pub(crate) meta_module_pending: Option<Atom>,
    pub(crate) meta_rejected: bool,
    pub(crate) meta_tracer: Option<dreamvm_trace::registry::MetaTracer>,
    pub(crate) options: dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions,
    pub(crate) functions: Vec<(erly_symbols::Atom, erly_symbols::Atom, u32)>,
    pub(crate) preparation: dreamvm_bif_erlang::trace::SelectedTraceCallPatternPreparation,
    pub(crate) snapshot_ready: bool,
    pub(crate) expected_vm_generation: u64,
    pub(crate) match_count: usize,
    pub(crate) dispatch: SelectedTracePatternDispatch,
}

// The detach session retains its source rollback state before compilation can resume.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedTracePatternCompileState {
    Admission,
    AwaitingDetach,
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    CancelledDetach(dreamvm_gc::ProcessOwnedTermCohortDetachCancellation),
    Compiling(SelectedTraceMatchCompileWorkspace),
    Ready(Arc<SelectedTraceMatchProgram>),
    Flags {
        cursor: ExecutionWord,
        options: dreamvm_bif_erlang::trace::SelectedTraceCallPatternOptions,
        ready: bool,
    },
    Publication(dreamvm_bif_erlang::trace::SelectedTracePatternPublication),
}

/// Original trace-pattern operation awaiting guard-free contained retirement.
#[doc(hidden)]
pub enum OwnedTracePatternStateRetirement {
    /// Complete original holder.
    Holder(SelectedTracePatternCompileOwner),
}

/// Process-owned compile continuation for one selected pattern.
///
/// Before detachment the source remains in its original argument register.
/// A bounded detach session
/// then owns every live source word under the selected root inventory. After
/// detachment the compiler workspace or completed program is the sole owner.
#[doc(hidden)]
pub struct SelectedTracePatternCompileHolder {
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) plan: SelectedTracePatternPlan,
    /// Whether one dispatch attempt has already borne the call opcode cost.
    pub(crate) call_cost_paid: bool,
    pub(crate) state: SelectedTracePatternCompileState,
}

/// Original trace-pattern operation, admitted before acquiring session owners.
#[doc(hidden)]
pub struct SelectedTracePatternCompileOwner {
    pub(crate) live: Vec<SelectedTracePatternCompileHolder>,
}

impl core::ops::Deref for SelectedTracePatternCompileOwner {
    type Target = SelectedTracePatternCompileHolder;

    fn deref(&self) -> &Self::Target {
        &self.live[0]
    }
}

impl core::ops::DerefMut for SelectedTracePatternCompileOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.live[0]
    }
}

impl SelectedTracePatternCompileOwner {
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged unpublished original holder"
    )]
    pub(crate) fn try_admit(
        holder: SelectedTracePatternCompileHolder,
    ) -> Result<Self, SelectedTracePatternCompileHolder> {
        let mut live = Vec::new();
        if live.try_reserve_exact(1).is_err() {
            return Err(holder);
        }
        live.push(holder);
        Ok(Self { live })
    }

    pub(crate) fn retire(self) -> std::thread::Result<()> {
        let mut first = None;
        for mut holder in self.live {
            if let Some(admission) = holder.plan.meta_admission.take() {
                let result = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    admission.retire()
                })) {
                    Ok(result) => result,
                    Err(incident) => Err(incident),
                };
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        contain_inline_owned_drop(incident);
                    }
                }
            }
            // These are independent original graph/code owners. Withdraw each
            // before destructor entry so a panic cannot skip later retirement.
            for result in [
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(holder.plan.meta_tracer.take())
                })),
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drop(holder.plan.session_handle.take())
                })),
            ] {
                if let Err(incident) = result {
                    if first.is_none() {
                        first = Some(incident);
                    } else {
                        contain_inline_owned_drop(incident);
                    }
                }
            }
            let state = core::mem::replace(
                &mut holder.state,
                SelectedTracePatternCompileState::Admission,
            );
            let result = match state {
                SelectedTracePatternCompileState::CancelledDetach(detach) => {
                    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| detach.retire()))
                    {
                        Ok(result) => result,
                        Err(incident) => Err(incident),
                    }
                }
                state => std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(state))),
            };
            if let Err(incident) = result {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    contain_inline_owned_drop(incident);
                }
            }
            if let Err(incident) =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop(holder)))
            {
                if first.is_none() {
                    first = Some(incident);
                } else {
                    contain_inline_owned_drop(incident);
                }
            }
        }
        first.map_or(Ok(()), Err)
    }
}

/// Record whether a retained trace call has already borne its opcode cost.
///
/// The holder invokes this only after detachment reaches Compiling or Ready.
/// Returning `false` identifies the one dispatch attempt that pays the call;
/// every later compiler, capacity, or publication retry returns `true`.
pub(crate) fn selected_trace_pattern_call_cost_already_paid(call_cost_paid: &mut bool) -> bool {
    let already_paid = *call_cost_paid;
    *call_cost_paid = true;
    already_paid
}

pub(crate) struct SelectedCallTracePendingEmission {
    pub(crate) session_id: u64,
    pub(crate) meta_probe: bool,
    pub(crate) flags: u32,
    pub(crate) destination: dreamvm_trace::registry::SelectedTraceDestination,
    pub(crate) recipe: dreamvm_process::ResidentCallTraceRecipe,
}

// The detach session retains the exact trace source across capacity retries.
#[allow(clippy::large_enum_variant)]
pub(crate) enum SelectedCallTraceSource {
    Building(ProcessWord),
    AwaitingDetach(ProcessWord),
    Detaching(dreamvm_gc::ProcessOwnedTermCohortDetachSession),
    Ready(dreamvm_term::OwnedTerm),
}

/// Scalar trace terminals whose lock-scoped installation cannot retire roots.
#[doc(hidden)]
#[derive(Clone, Copy, Debug)]
pub enum SelectedCallTraceScalarResult {
    /// The prior VM trace-control word.
    TraceControlWord(u32),
    /// A trace action's boolean terminal.
    Boolean(bool),
}

pub(crate) struct SelectedCallTracePrimitive {
    pub(crate) opcode: dreamvm_ets::SelectedTraceCallOpcode,
    pub(crate) sources: Vec<dreamvm_term::OwnedTerm>,
    pub(crate) arguments: Vec<ProcessWord>,
    pub(crate) next: usize,
    pub(crate) invoked: bool,
    pub(crate) once_plan: Option<PreparedTermBuildPlan>,
    pub(crate) scalar_result: Option<SelectedCallTraceScalarResult>,
    pub(crate) result: Option<SelectedCallTraceSource>,
}

/// Continuation spanning selected call matching and publication.
///
/// The synthetic argument list and bounded detach retain exact process roots
/// until canonical immutable ownership is ready. All routes then observe that
/// same source. Each event remains in this running process until the scheduler
/// commits it to the exact tracer producer, so retry cannot let the callee body
/// overtake the event.
pub(crate) enum SelectedCallTracePurpose {
    Entry,
    EtsPredicate {
        ets_generation: core::num::NonZeroU64,
        owner: ExecutionModuleDispatchBorrow,
    },
    Return {
        frame_depth: usize,
        caller: Option<(Atom, Atom, u32)>,
        return_to_phase: bool,
    },
}

/// One cold call-trace transaction, admitted before marks or effects move.
/// The sole populated slot keeps the existing root and retirement authority.
pub(crate) struct SelectedCallTraceEvaluationOwner(
    pub(crate) Vec<SelectedCallTraceEvaluationHolder>,
);

impl SelectedCallTraceEvaluationOwner {
    // Admission retains the interpreter's existing same-IP retry protocol.
    #[allow(clippy::result_large_err)]
    pub(crate) fn reserve(
        resume_ip: usize,
    ) -> Result<Vec<SelectedCallTraceEvaluationHolder>, InterpError> {
        let mut slot = Vec::new();
        slot.try_reserve_exact(1)
            .map_err(|_| InterpError::SelectedTraceSemanticService {
                resume_ip,
                allocation_retry: true,
            })?;
        Ok(slot)
    }

    pub(crate) fn publish(
        mut slot: Vec<SelectedCallTraceEvaluationHolder>,
        holder: SelectedCallTraceEvaluationHolder,
    ) -> Self {
        debug_assert!(slot.is_empty() && slot.capacity() >= 1);
        slot.push(holder);
        Self(slot)
    }
}

impl core::ops::Deref for SelectedCallTraceEvaluationOwner {
    type Target = SelectedCallTraceEvaluationHolder;

    fn deref(&self) -> &Self::Target {
        &self.0[0]
    }
}

impl core::ops::DerefMut for SelectedCallTraceEvaluationOwner {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0[0]
    }
}

/// Cancellation-only admitted slot. Every resident coordinate is erased before
/// transfer; it cannot resume or expose execution roots after the lease ends.
#[doc(hidden)]
pub struct SelectedCallTraceRetirement(pub(crate) SelectedCallTraceEvaluationOwner);

impl SelectedCallTraceRetirement {
    pub(crate) fn prepare(mut owner: SelectedCallTraceEvaluationOwner, nil: ProcessWord) -> Self {
        fn erase(source: &mut Option<SelectedCallTraceSource>, nil: ProcessWord) {
            match source {
                Some(
                    SelectedCallTraceSource::Building(_)
                    | SelectedCallTraceSource::AwaitingDetach(_),
                ) => *source = None,
                Some(SelectedCallTraceSource::Detaching(session)) => {
                    session.visit_roots_mut(|word| *word = nil)
                }
                Some(SelectedCallTraceSource::Ready(_)) | None => {}
            }
        }
        erase(&mut owner.arguments_source, nil);
        if let Some(primitive) = &mut owner.primitive {
            primitive.arguments.clear();
            erase(&mut primitive.result, nil);
        }
        Self(owner)
    }

    pub(crate) fn retire(mut self) -> std::thread::Result<()> {
        let mut holder = self
            .0
            .0
            .pop()
            .expect("one admitted call trace retires once");
        let mut first = None;
        fn settle(
            first: &mut Option<Box<dyn std::any::Any + Send>>,
            result: std::thread::Result<()>,
        ) {
            if let Err(incident) = result {
                if first.is_none() {
                    *first = Some(incident);
                } else {
                    contain_inline_owned_drop(incident);
                }
            }
        }
        macro_rules! retire {
            ($value:expr) => {
                settle(
                    &mut first,
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drop($value))),
                );
            };
        }
        for route in std::mem::take(&mut holder.routes) {
            retire!(route);
        }
        if let Some(owner) = holder.meta_callback.take() {
            settle(&mut first, owner.retire());
        }
        retire!(holder.workspace.take());
        retire!(holder.exact_inputs.take());
        retire!(std::mem::take(&mut holder.source_cache));
        retire!(holder.arguments_source.take());
        retire!(holder.expression_result.take());
        retire!(holder.pending_emission.take());
        retire!(holder.armed_return_trace.take());
        if let Some(mut primitive) = holder.primitive.take() {
            for source in std::mem::take(&mut primitive.sources) {
                retire!(source);
            }
            retire!(primitive.once_plan.take());
            retire!(primitive.result.take());
            retire!(primitive);
        }
        retire!(holder);
        first.map_or(Ok(()), Err)
    }
}

pub(crate) struct SelectedCallTraceEvaluationHolder {
    pub(crate) purpose: SelectedCallTracePurpose,
    pub(crate) generation: core::num::NonZeroU64,
    pub(crate) resume_ip: usize,
    pub(crate) provider_generation: u64,
    pub(crate) tracee: Pid,
    pub(crate) module: Atom,
    pub(crate) function: Atom,
    pub(crate) arity: u32,
    pub(crate) routes: Vec<dreamvm_trace::registry::SelectedCallTraceRoute>,
    pub(crate) supports_exception_trace: bool,
    pub(crate) include_global: bool,
    pub(crate) tail_call: bool,
    pub(crate) caller_mfa: Option<(Atom, Atom, u32)>,
    pub(crate) process_dump: Vec<u8>,
    pub(crate) caller_line: Option<ResidentStacktraceFrame>,
    pub(crate) stack_frames: Vec<ResidentStacktraceFrame>,
    pub(crate) next_route: usize,
    pub(crate) workspace: Option<SelectedTraceMatchEvaluationWorkspace>,
    pub(crate) pending_emission: Option<SelectedCallTracePendingEmission>,
    pub(crate) meta_callback: Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>>,
    pub(crate) meta_probe_accepted: bool,
    pub(crate) armed_return_trace: Option<ReturnAttachmentBox>,
    pub(crate) arguments_source: Option<SelectedCallTraceSource>,
    pub(crate) exact_inputs: Option<selected_call_trace::SourceRequest>,
    pub(crate) source_cache: selected_call_trace::SourceCache,
    pub(crate) expression_result: Option<dreamvm_term::OwnedTerm>,
    pub(crate) primitive: Option<SelectedCallTracePrimitive>,
}

pub(crate) enum SelectedCallTraceInputFailure {
    Invalid,
    Storage,
}

#[derive(Clone, Copy)]
pub(crate) enum SelectedCallTraceInput {
    ArgumentList(usize),
    // Resident arguments are served by the exact source request, not this
    // rootless semantic path. Only their exclusion matters here.
    Argument,
    SelfPid,
    CallerMfa,
    CallerModule,
    CallerFunction,
    CallerArity,
    ProcessDump,
}

// Preserve inline scheduler handoffs without allocating on the Err path.
#[allow(clippy::result_large_err)]
impl ProcessImpl {
    pub(crate) fn request_selected_trace_pattern_source(
        &mut self,
        plan: SelectedTracePatternPlan,
    ) -> Result<(), InterpError> {
        let Some(holder) = self.selected_trace_pattern_compile.as_mut() else {
            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
        };
        if !matches!(
            holder.state,
            SelectedTracePatternCompileState::Admission
                | SelectedTracePatternCompileState::Flags { .. }
        ) {
            return Err(SelectedTracePatternSourceFailure::StaleRequest.into());
        }
        holder.plan = plan;
        holder.call_cost_paid = false;
        holder.state = SelectedTracePatternCompileState::AwaitingDetach;
        let generation = holder.generation;
        Err(InterpError::SelectedTracePatternSourceRequested {
            request: SelectedTracePatternSourceRequest {
                generation,
                resume_ip: self.ip,
                _thread_bound: core::marker::PhantomData,
            },
        })
    }

    fn validate_selected_trace_pattern_source_request(
        &self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<(), SelectedTracePatternSourceFailure> {
        let holder = self
            .selected_trace_pattern_compile
            .as_ref()
            .ok_or(SelectedTracePatternSourceFailure::StaleRequest)?;
        if holder.generation != request.generation || holder.resume_ip != request.resume_ip {
            return Err(SelectedTracePatternSourceFailure::StaleRequest);
        }
        Ok(())
    }

    /// Mark the first post-detach dispatch that bears the trace call cost.
    ///
    /// The initial source handoff refunds its speculative opcode cost. Once the
    /// owned source reaches the compiler, the first same-IP dispatch attempt
    /// pays that cost, including when the budget boundary yields before the
    /// handler runs. Later compiler, capacity, and publication-conflict retries
    /// preserve only their explicit bounded work charges.
    pub(crate) fn selected_trace_pattern_call_cost_already_paid(
        &mut self,
        resume_ip: usize,
    ) -> bool {
        let Some(holder) = self.selected_trace_pattern_compile.as_mut() else {
            return false;
        };
        if holder.resume_ip != resume_ip
            || matches!(
                holder.state,
                SelectedTracePatternCompileState::Admission
                    | SelectedTracePatternCompileState::AwaitingDetach
                    | SelectedTracePatternCompileState::Detaching(_)
            )
        {
            return false;
        }
        selected_trace_pattern_call_cost_already_paid(&mut holder.call_cost_paid)
    }

    /// Whether this request already owns its bounded source detach.
    #[doc(hidden)]
    pub fn selected_trace_pattern_detach_installed(
        &self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<bool, SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        let holder = self
            .selected_trace_pattern_compile
            .as_ref()
            .expect("validated selected trace-pattern holder");
        Ok(matches!(
            holder.state,
            SelectedTracePatternCompileState::Detaching(_)
        ))
    }

    /// Withdraw a plan from the exact trace-pattern compilation stage.
    #[doc(hidden)]
    pub fn take_trace_pattern_source_build(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        match &mut self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated holder")
            .state
        {
            SelectedTracePatternCompileState::Compiling(workspace) => {
                Ok(workspace.take_source_build())
            }
            _ => Ok(None),
        }
    }

    /// Restore a refused trace-pattern normalization plan.
    #[doc(hidden)]
    pub fn restore_trace_pattern_source_build(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        match &mut self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated holder")
            .state
        {
            SelectedTracePatternCompileState::Compiling(workspace) => workspace
                .restore_source_build(plan)
                .map_err(|_| SelectedTracePatternSourceFailure::Detach),
            _ => Err(SelectedTracePatternSourceFailure::StaleRequest),
        }
    }

    /// Install the normalized source in its original trace-pattern compiler.
    #[doc(hidden)]
    pub fn finish_trace_pattern_source_build(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        source: OwnedTerm,
    ) -> Result<(), SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        match &mut self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated holder")
            .state
        {
            SelectedTracePatternCompileState::Compiling(workspace) => workspace
                .finish_source_build(source)
                .map_err(|_| SelectedTracePatternSourceFailure::Detach),
            _ => Err(SelectedTracePatternSourceFailure::StaleRequest),
        }
    }

    /// Observe the exact parser-local module awaiting canonical qualification.
    #[doc(hidden)]
    pub fn selected_trace_pattern_pending_module(
        &self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<Option<Atom>, SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        Ok(self
            .selected_trace_pattern_compile
            .as_ref()
            .expect("qualified trace plan")
            .plan
            .meta_module_pending
            .clone())
    }

    /// Borrow the one code-permission cohort retained by this parser.
    #[doc(hidden)]
    pub fn selected_trace_pattern_admission(
        &self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<
        Option<Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>>,
        SelectedTracePatternSourceFailure,
    > {
        self.validate_selected_trace_pattern_source_request(request)?;
        Ok(self
            .selected_trace_pattern_compile
            .as_ref()
            .expect("qualified trace plan")
            .plan
            .meta_admission
            .clone())
    }

    /// Install or replace one qualified cohort, retiring the previous pin postlease.
    #[doc(hidden)]
    pub fn install_selected_trace_pattern_admission(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        admission: Arc<dyn dreamvm_bif_traits::SelectedTraceAdmissionCohort>,
    ) {
        self.validate_selected_trace_pattern_source_request(request)
            .expect("admission retains its exact parser");
        let old = self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("qualified trace plan")
            .plan
            .meta_admission
            .replace(admission);
        if let Some(old) = old {
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::TraceAdmission(old),
            );
        }
    }

    /// Settle option qualification before the parser advances to another flag.
    #[doc(hidden)]
    pub fn finish_selected_trace_pattern_module(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        accepted: bool,
    ) {
        self.validate_selected_trace_pattern_source_request(request)
            .expect("module qualification retains parser");
        let plan = &mut self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("qualified trace plan")
            .plan;
        assert!(plan.meta_module_pending.take().is_some());
        plan.meta_rejected = !accepted;
    }

    /// Park on the exact code gate without turning its wake into a BEAM answer.
    #[doc(hidden)]
    pub fn park_selected_trace_pattern_permission(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        module: Atom,
        retry: dreamvm_code_server::CodePermissionRetry,
    ) {
        self.validate_selected_trace_pattern_source_request(request)
            .expect("permission wait retains parser");
        self.park_code_permission_retry(
            retry,
            ModuleActivationRetryOperation::TracePattern,
            module,
        );
    }

    /// Start one trace-pattern source detach under the exact process owner.
    #[doc(hidden)]
    pub fn start_selected_trace_pattern_detach(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        heap_scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        SelectedTracePatternSourceFailure,
    > {
        self.validate_selected_trace_pattern_source_request(request)?;
        if !matches!(
            self.selected_trace_pattern_compile
                .as_ref()
                .expect("validated selected trace-pattern holder")
                .state,
            SelectedTracePatternCompileState::AwaitingDetach
        ) {
            return Err(SelectedTracePatternSourceFailure::StaleRequest);
        }
        let source_index = self
            .selected_trace_pattern_compile
            .as_ref()
            .expect("validated selected trace-pattern holder")
            .plan
            .source_index;
        let source = self
            .x_regs
            .get(source_index)
            .copied()
            .ok_or(SelectedTracePatternSourceFailure::SourceUnavailable)?;
        let state = self
            .selected_trace_pattern_compile
            .as_ref()
            .expect("validated selected trace-pattern holder")
            .plan
            .meta_state
            .as_ref()
            .map(|(_, word)| *word);
        let sources = [source, state.unwrap_or(self.nil_word)];
        let detach = match heap_scope.start_owned_term_cohort_detach(
            lease,
            sources[..if state.is_some() { 2 } else { 1 }].to_vec(),
        ) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        self.selected_trace_pattern_compile
            .as_mut()
            .expect("validated selected trace-pattern holder")
            .state = SelectedTracePatternCompileState::Detaching(detach);
        Ok(Ok(()))
    }

    /// Lend the exact bounded source detach inside its compile holder.
    #[doc(hidden)]
    pub fn with_selected_trace_pattern_detach_mut<R>(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, SelectedTracePatternSourceFailure> {
        self.validate_selected_trace_pattern_source_request(request)?;
        let SelectedTracePatternCompileState::Detaching(detach) = &mut self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated selected trace-pattern holder")
            .state
        else {
            return Err(SelectedTracePatternSourceFailure::StaleRequest);
        };
        Ok(use_detach(detach))
    }

    /// Withdraw a ready source detach for immutable publication.
    #[doc(hidden)]
    pub fn take_selected_trace_pattern_detach(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, SelectedTracePatternSourceFailure>
    {
        self.validate_selected_trace_pattern_source_request(request)?;
        let holder = self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated selected trace-pattern holder");
        let holder: &mut SelectedTracePatternCompileHolder = holder;
        let state = core::mem::replace(
            &mut holder.state,
            SelectedTracePatternCompileState::AwaitingDetach,
        );
        match state {
            SelectedTracePatternCompileState::Detaching(detach) => Ok(detach),
            state => {
                holder.state = state;
                Err(SelectedTracePatternSourceFailure::StaleRequest)
            }
        }
    }

    /// Install the exact detached source into its process-owned compiler.
    #[doc(hidden)]
    pub fn finish_selected_trace_pattern_detach(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
        cohort: dreamvm_term::OwnedTermCohort,
        backtrace_depth: usize,
    ) -> Result<
        (),
        (
            SelectedTracePatternSourceFailure,
            dreamvm_term::OwnedTermCohort,
        ),
    > {
        if let Err(failure) = self.validate_selected_trace_pattern_source_request(request) {
            return Err((failure, cohort));
        }
        let holder = self
            .selected_trace_pattern_compile
            .as_mut()
            .expect("validated selected trace-pattern holder");
        let holder: &mut SelectedTracePatternCompileHolder = holder;
        if !matches!(
            holder.state,
            SelectedTracePatternCompileState::AwaitingDetach
        ) || cohort.len()
            != if holder.plan.meta_state.is_some() {
                2
            } else {
                1
            }
        {
            return Err((SelectedTracePatternSourceFailure::StaleRequest, cohort));
        }
        let mut sources = cohort.into_terms();
        let source = sources
            .next()
            .expect("a one-source trace-pattern cohort retains its source");
        if let Some((module, _)) = holder.plan.meta_state.take() {
            let state = sources.next().expect("the same detach retains meta State");
            holder.plan.meta_tracer =
                Some(dreamvm_trace::registry::MetaTracer::Module { module, state });
        }
        assert!(sources.next().is_none());
        holder.state = if holder.plan.source_kind == SelectedTracePatternSourceKind::Compile {
            let target = holder.plan.subject.target();
            SelectedTracePatternCompileState::Compiling(
                SelectedTraceMatchCompileWorkspace::with_backtrace_depth(
                    source,
                    target,
                    backtrace_depth,
                ),
            )
        } else {
            // Simple sources are portable atoms or nil, so their detached role
            // has no opaque resource to retire under this owner visit.
            drop(source);
            SelectedTracePatternCompileState::Publication(match holder.plan.source_kind {
                SelectedTracePatternSourceKind::Disable => {
                    dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Disable
                }
                _ => dreamvm_bif_erlang::trace::SelectedTracePatternPublication::Enable,
            })
        };
        Ok(())
    }

    pub(crate) fn clear_selected_trace_pattern_compile(&mut self) {
        if let Some(mut owner) = self.selected_trace_pattern_compile.take() {
            let state = core::mem::replace(
                &mut owner.state,
                SelectedTracePatternCompileState::Admission,
            );
            owner.state = match state {
                SelectedTracePatternCompileState::Detaching(detach) => {
                    SelectedTracePatternCompileState::CancelledDetach(detach.into_cancellation())
                }
                state => state,
            };
            self.retain_resident_code_mutation_retirement(
                ResidentCodeMutationRetirement::OwnedTracePatternState(
                    OwnedTracePatternStateRetirement::Holder(owner),
                ),
            );
        }
    }

    /// Abort an uninstalled selected trace source request.
    #[doc(hidden)]
    pub fn abort_selected_trace_pattern_source(
        &mut self,
        request: &SelectedTracePatternSourceRequest,
    ) -> Result<(), SelectedTracePatternSourceFailure> {
        let holder = self
            .selected_trace_pattern_compile
            .as_ref()
            .ok_or(SelectedTracePatternSourceFailure::StaleRequest)?;
        if holder.generation != request.generation || holder.resume_ip != request.resume_ip {
            return Err(SelectedTracePatternSourceFailure::StaleRequest);
        }
        self.clear_selected_trace_pattern_compile();
        Ok(())
    }

    /// The argument source remains ahead of every match and callee entry.
    #[doc(hidden)]
    pub fn selected_call_trace_source_request(&self) -> Option<SelectedCallTraceSourceRequest> {
        let holder = self.selected_call_trace.as_ref()?;
        if holder.primitive.is_none()
            && matches!(
                holder.arguments_source.as_ref()?,
                SelectedCallTraceSource::Ready(_)
            )
            && !holder.exact_inputs.as_ref().is_some_and(|request| {
                request.literal_plan_pending()
                    || request.map_finish_pending()
                    || request.expression_service_pending()
            })
        {
            return None;
        }
        Some(SelectedCallTraceSourceRequest {
            primitive_result: holder
                .primitive
                .as_ref()
                .is_some_and(|primitive| primitive.result.is_some()),
            generation: holder.generation,
            resume_ip: holder.resume_ip,
            tracee: self.pid.clone(),
            _thread_bound: core::marker::PhantomData,
        })
    }

    fn validate_selected_call_trace_source(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if let SelectedCallTracePurpose::EtsPredicate {
            ets_generation,
            owner,
        } = &holder.purpose
        {
            let ets = self
                .resident_ets
                .as_ref()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            if ets.generation != *ets_generation
                || ets.resume_ip != holder.resume_ip
                || !matches!(
                    ets.operation,
                    ResidentEtsOperation::Select
                        | ResidentEtsOperation::SelectReverse
                        | ResidentEtsOperation::SelectDelete
                        | ResidentEtsOperation::SelectReplace
                        | ResidentEtsOperation::SelectCount
                        | ResidentEtsOperation::RunMatchSpec
                )
                || !ets.owner.same_dispatch_owner(owner)
            {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest);
            }
        }
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || request.tracee != self.pid
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        Ok(())
    }

    fn selected_call_trace_source_slot(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<&Option<SelectedCallTraceSource>, SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if request.primitive_result {
            Ok(&holder
                .primitive
                .as_ref()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
                .result)
        } else {
            Ok(&holder.arguments_source)
        }
    }

    fn selected_call_trace_source_slot_mut(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<&mut Option<SelectedCallTraceSource>, SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if request.primitive_result {
            Ok(&mut holder
                .primitive
                .as_mut()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
                .result)
        } else {
            Ok(&mut holder.arguments_source)
        }
    }

    /// Publish the completed map value at its exact call boundary.
    /// Returns `Some(true)` only for a retained storage retry.
    #[doc(hidden)]
    pub fn finish_selected_call_trace_map_lookup(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<bool>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let Some(source) = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
        else {
            return Ok(None);
        };
        if !source.map_finish_pending() {
            return Ok(None);
        }
        source
            .finish_map_lookup(lease)
            .map(Some)
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Admit exact argument seats before moving the pending primitive recipe.
    #[doc(hidden)]
    pub fn prepare_selected_call_trace_primitive(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        nil: ProcessWord,
    ) -> Result<bool, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let holder = self
            .selected_call_trace
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if holder.primitive.is_some() {
            return Ok(true);
        }
        let Some(source) = holder.exact_inputs.as_mut() else {
            return Ok(false);
        };
        let Some(count) = source.expression_primitive_argument_count() else {
            return Ok(false);
        };
        let mut arguments = Vec::new();
        arguments
            .try_reserve_exact(count)
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?;
        arguments.resize(count, nil);
        let primitive = source
            .take_expression_primitive()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        holder.primitive = Some(SelectedCallTracePrimitive {
            opcode: primitive.opcode,
            sources: primitive.arguments,
            arguments,
            next: 0,
            invoked: false,
            once_plan: None,
            scalar_result: None,
            result: None,
        });
        Ok(true)
    }

    /// Borrow one retained canonical operand for its exact prepared seat.
    #[doc(hidden)]
    pub fn selected_call_trace_primitive_operand(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<Option<OwnedTerm>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        Ok(primitive.sources.get(primitive.next).cloned())
    }

    /// Publish one imported operand before the primitive invocation.
    #[doc(hidden)]
    pub fn install_selected_call_trace_primitive_operand(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        mut built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if primitive.invoked {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(
            primitive
                .arguments
                .get_mut(primitive.next)
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?,
        );
        primitive.next += 1;
        drop(literal_area_admissions);
        Ok(())
    }

    /// Inspect the validated primitive operator at the current trace boundary.
    #[doc(hidden)]
    pub fn selected_call_trace_primitive_opcode(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<dreamvm_ets::SelectedTraceCallOpcode, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .map(|primitive| primitive.opcode)
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)
    }

    /// Validate the existing token component catalog against trace operands.
    #[doc(hidden)]
    pub fn selected_call_trace_seq_trace_operation(
        &self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<
        Result<dreamvm_process::process_bif::SelectedSeqTraceOperation, ExceptionSpec>,
        SelectedCallTraceEmissionFailure,
    > {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let backend = ResidentStatelessBifTermBackend {
            arguments: &primitive.arguments,
            scope: std::cell::RefCell::new(scope),
        };
        let brand = NativeCallBrand::new();
        let args = BifArgs::from_scope(TermScope::from_backend(&brand, &backend));
        Ok(dreamvm_bif_erlang::seq_trace::selected_seq_trace_operation(
            args, true,
        ))
    }

    /// Bind one authoritative trace body action to the existing yielding owner.
    #[doc(hidden)]
    pub fn selected_call_trace_action_start(
        &self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        vm: &dreamvm_bif_erlang::vm_registries::VmRegistries,
        action: dreamvm_bif_erlang::trace::SelectedMatchTraceAction,
    ) -> Result<
        Result<dreamvm_error::YieldingBifStart, ExceptionSpec>,
        SelectedCallTraceEmissionFailure,
    > {
        let (session, generation) = self.selected_call_trace_action_session(request)?;
        let primitive = self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        Ok(start_selected_trace_action(
            &primitive.arguments,
            scope,
            vm,
            (session, generation),
            &self.pid,
            action,
        ))
    }

    /// Mark a special operation once before its owner can commit an effect.
    #[doc(hidden)]
    pub fn begin_selected_call_trace_special(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if primitive.invoked || primitive.next != primitive.arguments.len() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        primitive.invoked = true;
        Ok(())
    }

    /// Validate the TCW scalar through its exact inventoried operand seat.
    #[doc(hidden)]
    pub fn selected_call_trace_control_word_value(
        &self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<Option<u32>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let word = *self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .and_then(|primitive| primitive.arguments.first())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| value.integer_sign_magnitude())
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?
            .map(|value| match value {
                dreamvm_term::RegionSetIntegerSignMagnitude::Nonnegative(value) => {
                    u32::try_from(value).ok()
                }
                _ => None,
            })
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Publish the prior TCW using scalar-only work under the owning VM lock.
    /// Operand owners retire only after this callback returns and unlocks.
    #[doc(hidden)]
    pub fn publish_selected_call_trace_control_word_result(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        prior: u32,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.publish_selected_call_trace_scalar_result(
            request,
            SelectedCallTraceScalarResult::TraceControlWord(prior),
        )
    }

    /// Stage a callback-free scalar terminal under the owning state lock.
    #[doc(hidden)]
    pub fn publish_selected_call_trace_scalar_result(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        result: SelectedCallTraceScalarResult,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if !primitive.invoked || primitive.scalar_result.is_some() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        primitive.scalar_result = Some(result);
        Ok(())
    }

    /// Consume the retained scalar terminal outside the owning state lock.
    #[doc(hidden)]
    pub fn take_selected_call_trace_scalar_result(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<Option<SelectedCallTraceScalarResult>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        Ok(self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .and_then(|primitive| primitive.scalar_result.take()))
    }

    /// Read the exact current program session for a selected trace action.
    #[doc(hidden)]
    pub fn selected_call_trace_action_session(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<(u64, u64), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let holder = self
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if !matches!(holder.purpose, SelectedCallTracePurpose::Entry) {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        holder
            .routes
            .get(holder.next_route)
            .map(|route| (route.session_id, holder.provider_generation))
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)
    }

    /// Project a silent operand without guessing its physical representation.
    /// Nonboolean values are an OTP-defined no-op.
    #[doc(hidden)]
    pub fn selected_call_trace_silent_value(
        &self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
    ) -> Result<Option<bool>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let word = *self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .and_then(|primitive| primitive.arguments.first())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| value.as_atom())
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?
            .map(|value| {
                value.and_then(|atom| match atom.as_str() {
                    "true" => Some(true),
                    "false" => Some(false),
                    _ => None,
                })
            })
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Invoke one selected match-spec primitive over its inventoried seats.
    /// Both call tracing and match_spec_test use this one native backend.
    pub(crate) fn invoke_selected_semantic_primitive(
        primitive: &mut SelectedCallTracePrimitive,
        fcalls: &mut i32,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
    ) -> Result<Option<ResidentStatelessBifInvocation>, SelectedCallTraceEmissionFailure> {
        if primitive.invoked {
            return Ok(None);
        }
        if primitive.next != primitive.arguments.len() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        invoke_selected_trace_primitive(
            primitive.opcode,
            &primitive.arguments,
            &mut primitive.invoked,
            fcalls,
            scope,
            table,
        )
    }

    /// Invoke the existing selected primitive exactly once over inventoried seats.
    #[doc(hidden)]
    pub fn invoke_selected_call_trace_primitive(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        table: &dreamvm_bif_erlang::BifTable,
    ) -> Result<Option<ResidentStatelessBifInvocation>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        Self::invoke_selected_semantic_primitive(primitive, &mut self.fcalls, scope, table)
    }

    /// Move primitive operands into the one yielding slab before resuming it.
    #[doc(hidden)]
    pub fn install_selected_call_trace_primitive_yielding(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        start: dreamvm_error::YieldingBifStart,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        if self.yielding_bif.is_some() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if primitive.result.is_some() || primitive.next != primitive.arguments.len() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        let generation = self
            .next_yielding_bif_generation
            .ok_or(SelectedCallTraceEmissionFailure::Publication)?;
        let mut candidate = ResidentYieldingBif::prepare(
            generation,
            start,
            &primitive.arguments,
            None,
            self.nil_word,
        )
        .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?;
        primitive.invoked = true;
        candidate.trace_origin = Some((request.generation, request.resume_ip));
        primitive.result = Some(SelectedCallTraceSource::Building(self.nil_word));
        primitive.arguments.clear();
        self.next_yielding_bif_generation = generation
            .get()
            .checked_add(1)
            .and_then(core::num::NonZeroU64::new);
        self.yielding_bif = Some(candidate);
        Ok(())
    }

    /// Whether the sole yielding slab belongs to the current trace expression.
    #[doc(hidden)]
    pub fn resident_yielding_is_call_trace(&self) -> bool {
        self.yielding_bif
            .as_ref()
            .is_some_and(|wrapper| wrapper.trace_origin.is_some())
    }

    /// Catch only a semantic primitive exception in the retained ETS expression.
    #[doc(hidden)]
    pub fn publish_selected_call_trace_yielding_exception(
        &mut self,
    ) -> Result<bool, dreamvm_error::YieldingResumeFailure> {
        let Some((generation, resume_ip)) = self
            .yielding_bif
            .as_ref()
            .and_then(|wrapper| wrapper.trace_origin)
        else {
            return Ok(false);
        };
        let holder = self
            .selected_call_trace
            .as_mut()
            .filter(|holder| {
                holder.generation == generation
                    && holder.resume_ip == resume_ip
                    && self.ip == resume_ip
            })
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        holder
            .exact_inputs
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?
            .finish_expression_primitive(Err(()))
            .map_err(|_| dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        holder.primitive = None;
        Ok(true)
    }

    /// Mark the exact yielding result ready for bounded canonical detachment.
    #[doc(hidden)]
    pub fn complete_selected_call_trace_yielding_result(
        &mut self,
    ) -> Result<(), dreamvm_error::YieldingResumeFailure> {
        let Some((generation, resume_ip)) = self
            .yielding_bif
            .as_ref()
            .and_then(|wrapper| wrapper.trace_origin)
        else {
            return Ok(());
        };
        let holder = self
            .selected_call_trace
            .as_mut()
            .filter(|holder| {
                holder.generation == generation
                    && holder.resume_ip == resume_ip
                    && self.ip == resume_ip
            })
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        let primitive = holder
            .primitive
            .as_mut()
            .ok_or(dreamvm_error::YieldingResumeFailure::BackendInvariant)?;
        let Some(SelectedCallTraceSource::Building(root)) = primitive.result.take() else {
            return Err(dreamvm_error::YieldingResumeFailure::BackendInvariant);
        };
        primitive.result = Some(SelectedCallTraceSource::AwaitingDetach(root));
        Ok(())
    }

    /// Pin one exact primitive operand only for the current terminal lease.
    #[doc(hidden)]
    pub fn pin_selected_call_trace_primitive_operand(
        &self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        index: usize,
    ) -> Result<RegionSetPinnedTerm, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let word = *self
            .selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .and_then(|primitive| primitive.arguments.get(index))
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        scope
            .with_term_ref(word, |value| {
                dreamvm_gc::ProcessTermScope::pin_term_ref(&value)
            })
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Finish an argument alias or an OTP semantic exception without replay.
    #[doc(hidden)]
    pub fn finish_selected_call_trace_primitive_owned(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        result: Result<OwnedTerm, ()>,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let holder = self
            .selected_call_trace
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if !holder
            .primitive
            .as_ref()
            .is_some_and(|primitive| primitive.invoked)
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        holder
            .exact_inputs
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
            .finish_expression_primitive(result)
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?;
        holder.primitive = None;
        Ok(())
    }

    /// Publish the result into an inventoried seat before bounded detachment.
    #[doc(hidden)]
    pub fn install_selected_call_trace_primitive_result(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        mut built: dreamvm_gc::ProcessBuiltTerm,
        nil: ProcessWord,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if !primitive.invoked || primitive.result.is_some() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        let mut result = nil;
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(&mut result);
        primitive.result = Some(SelectedCallTraceSource::AwaitingDetach(result));
        drop(literal_area_admissions);
        Ok(())
    }

    /// Preserve a callback-complete rootless plan across inventory retry.
    #[doc(hidden)]
    pub fn restore_selected_call_trace_primitive_plan(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        plan: PreparedTermBuildPlan,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let primitive = self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if !primitive.invoked || primitive.once_plan.is_some() || primitive.result.is_some() {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        primitive.once_plan = Some(plan);
        Ok(())
    }

    /// Transfer the retained once-only plan at its exact call boundary.
    #[doc(hidden)]
    pub fn take_selected_call_trace_primitive_plan(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<Option<PreparedTermBuildPlan>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        Ok(self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.primitive.as_mut())
            .and_then(|primitive| primitive.once_plan.take()))
    }

    /// Identify a result which must finish detachment before more expression work.
    #[doc(hidden)]
    pub const fn selected_call_trace_source_is_primitive_result(
        request: &SelectedCallTraceSourceRequest,
    ) -> bool {
        request.primitive_result
    }

    /// Resolve an exact canonical argument alias selected by the primitive.
    #[doc(hidden)]
    pub fn selected_call_trace_primitive_argument_source(
        &self,
        request: &SelectedCallTraceSourceRequest,
        index: usize,
    ) -> Result<OwnedTerm, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_ref()
            .and_then(|holder| holder.primitive.as_ref())
            .and_then(|primitive| primitive.sources.get(index))
            .cloned()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)
    }

    /// Finish the bounded source projection at the exact call boundary.
    #[doc(hidden)]
    pub fn finish_selected_call_trace_expression_projection(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        lease: &dreamvm_term::SchedulerTermLease,
    ) -> Result<Option<bool>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .map(|source| source.finish_expression_projection(lease))
            .transpose()
            .map(|result| result.flatten())
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Transfer the compound plan and its canonical source mapping together.
    #[doc(hidden)]
    pub fn take_selected_call_trace_expression_build(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<
        Option<(
            Vec<dreamvm_term::OwnedTerm>,
            dreamvm_term::PreparedTermBuildPlan,
        )>,
        SelectedCallTraceEmissionFailure,
    > {
        self.validate_selected_call_trace_source(request)?;
        Ok(self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .and_then(|source| source.take_expression_build())
            .map(|build| (build.sources, build.plan)))
    }

    /// Retain the same compound source mapping after a rootless build refusal.
    #[doc(hidden)]
    pub fn restore_selected_call_trace_expression_build(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        sources: Vec<dreamvm_term::OwnedTerm>,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
            .restore_expression_build(selected_call_trace::ExpressionBuild { sources, plan })
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Publish the once-built canonical compound into the retained expression.
    #[doc(hidden)]
    pub fn finish_selected_call_trace_expression_build(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        source: dreamvm_term::OwnedTerm,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
            .finish_expression_build(source)
            .map_err(|_| SelectedCallTraceEmissionFailure::Publication)
    }

    /// Transfer the sealed literal plan only at its exact running call boundary.
    #[doc(hidden)]
    pub fn take_selected_call_trace_literal_plan(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<Option<dreamvm_term::PreparedTermBuildPlan>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        match self
            .selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
        {
            Some(source) => source
                .take_literal_plan()
                .map_err(|_| SelectedCallTraceEmissionFailure::StaleRequest),
            None => Ok(None),
        }
    }

    /// Restore the same literal plan after a prepublication storage refusal.
    #[doc(hidden)]
    pub fn restore_selected_call_trace_literal_plan(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        plan: dreamvm_term::PreparedTermBuildPlan,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
            .restore_literal_plan(plan)
            .map_err(|_| SelectedCallTraceEmissionFailure::StaleRequest)
    }

    /// Retain the committed immutable literal for the existing exact comparer.
    #[doc(hidden)]
    pub fn finish_selected_call_trace_literal_source(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        source: OwnedTerm,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        self.selected_call_trace
            .as_mut()
            .and_then(|holder| holder.exact_inputs.as_mut())
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
            .finish_literal_source(source)
            .map_err(|_| SelectedCallTraceEmissionFailure::StaleRequest)
    }

    #[doc(hidden)]
    pub fn selected_call_trace_source_build_arity(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<Option<usize>, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let holder = self
            .selected_call_trace
            .as_ref()
            .expect("validated call source holder");
        Ok((!request.primitive_result
            && matches!(
                holder.arguments_source,
                Some(SelectedCallTraceSource::Building(_))
            ))
        .then_some(holder.arity as usize))
    }

    /// Read one original argument only for the current synthetic source build.
    ///
    /// # Errors
    /// Returns a stale request refusal for a different phase or argument extent.
    #[doc(hidden)]
    pub fn selected_call_trace_source_argument_word(
        &self,
        request: &SelectedCallTraceSourceRequest,
        index: usize,
    ) -> Result<ProcessWord, SelectedCallTraceEmissionFailure> {
        let arity = self
            .selected_call_trace_source_build_arity(request)?
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if index >= arity {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        self.x_regs
            .get(index)
            .copied()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)
    }

    #[doc(hidden)]
    pub fn install_selected_call_trace_source_list(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        mut built: dreamvm_gc::ProcessBuiltTerm,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let source = &mut self
            .selected_call_trace
            .as_mut()
            .expect("validated call source holder")
            .arguments_source;
        let Some(SelectedCallTraceSource::Building(root)) = source else {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        };
        let literal_area_admissions = built.take_literal_area_admission_custody();
        built.publish_into(root);
        *source = Some(SelectedCallTraceSource::AwaitingDetach(*root));
        drop(literal_area_admissions);
        Ok(())
    }

    #[doc(hidden)]
    pub fn selected_call_trace_source_detach_installed(
        &self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<bool, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        Ok(matches!(
            self.selected_call_trace_source_slot(request)?,
            Some(SelectedCallTraceSource::Detaching(_))
        ))
    }

    #[doc(hidden)]
    pub fn start_selected_call_trace_source_detach(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        scope: &mut dreamvm_gc::ProcessTermScope<'_>,
        lease: &SchedulerTermLease,
    ) -> Result<
        Result<(), dreamvm_gc::ProcessOwnedTermCohortDetachFailure>,
        SelectedCallTraceEmissionFailure,
    > {
        self.validate_selected_call_trace_source(request)?;
        let source = self.selected_call_trace_source_slot_mut(request)?;
        let Some(SelectedCallTraceSource::AwaitingDetach(root)) = source.as_ref() else {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        };
        let detach = match scope.start_owned_term_cohort_detach(lease, vec![*root]) {
            Ok(detach) => detach,
            Err(failure) => return Ok(Err(failure)),
        };
        *source = Some(SelectedCallTraceSource::Detaching(detach));
        Ok(Ok(()))
    }

    #[doc(hidden)]
    pub fn with_selected_call_trace_source_detach_mut<R>(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        use_detach: impl FnOnce(&mut dreamvm_gc::ProcessOwnedTermCohortDetachSession) -> R,
    ) -> Result<R, SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let Some(SelectedCallTraceSource::Detaching(detach)) =
            self.selected_call_trace_source_slot_mut(request)?.as_mut()
        else {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        };
        Ok(use_detach(detach))
    }

    #[doc(hidden)]
    pub fn take_selected_call_trace_source_detach(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
    ) -> Result<dreamvm_gc::ProcessOwnedTermCohortDetachSession, SelectedCallTraceEmissionFailure>
    {
        self.validate_selected_call_trace_source(request)?;
        let source = self.selected_call_trace_source_slot_mut(request)?;
        match source.take() {
            Some(SelectedCallTraceSource::Detaching(detach)) => Ok(detach),
            other => {
                *source = other;
                Err(SelectedCallTraceEmissionFailure::StaleRequest)
            }
        }
    }

    #[doc(hidden)]
    pub fn finish_selected_call_trace_source_detach(
        &mut self,
        request: &SelectedCallTraceSourceRequest,
        cohort: dreamvm_term::OwnedTermCohort,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        self.validate_selected_call_trace_source(request)?;
        let mut terms = cohort.into_terms();
        let source = terms
            .next()
            .ok_or(SelectedCallTraceEmissionFailure::Publication)?;
        if terms.next().is_some() {
            return Err(SelectedCallTraceEmissionFailure::Publication);
        }
        let holder = self
            .selected_call_trace
            .as_mut()
            .expect("validated call source holder");
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if request.primitive_result {
            let primitive = holder
                .primitive
                .as_ref()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            if primitive.result.is_some() {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest);
            }
            holder
                .exact_inputs
                .as_mut()
                .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?
                .finish_expression_primitive(Ok(source))
                .map_err(|_| SelectedCallTraceEmissionFailure::Publication)?;
            holder.primitive = None;
        } else {
            if holder.arguments_source.is_some() {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest);
            }
            holder.arguments_source = Some(SelectedCallTraceSource::Ready(source));
        }
        Ok(())
    }

    fn validate_selected_call_trace_request(
        &self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || holder.pending_emission.is_none()
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        Ok(())
    }

    /// Withdraw the exact destination recipe while its scheduler route forms.
    #[doc(hidden)]
    pub fn take_selected_call_trace_emission(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
        _current_provider_generation: u64,
    ) -> Result<
        (
            dreamvm_trace::registry::SelectedTraceDestination,
            dreamvm_process::ResidentCallTraceRecipe,
            u32,
        ),
        SelectedCallTraceEmissionFailure,
    > {
        self.validate_selected_call_trace_request(request)?;
        let pending = self
            .selected_call_trace
            .as_mut()
            .expect("a validated call-trace request retains its holder")
            .pending_emission
            .take()
            .expect("a validated call-trace request retains its recipe");
        Ok((pending.destination, pending.recipe, pending.flags))
    }

    /// Borrow the exact probe destination before any status or match effect.
    #[doc(hidden)]
    pub fn selected_meta_trace_probe_destination(
        &self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> Result<&dreamvm_trace::registry::SelectedTraceDestination, SelectedCallTraceEmissionFailure>
    {
        self.validate_selected_call_trace_request(request)?;
        if !request.meta_probe {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        Ok(&self
            .selected_call_trace
            .as_ref()
            .expect("qualified probe holder")
            .pending_emission
            .as_ref()
            .expect("qualified probe recipe")
            .destination)
    }

    /// Record builtin status and call acceptance without a foreign callback owner.
    #[doc(hidden)]
    pub fn accept_selected_builtin_meta_trace_probe(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        if !self.selected_meta_trace_removal_is_current(request) {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        self.selected_call_trace
            .as_mut()
            .expect("qualified builtin probe")
            .meta_probe_accepted = true;
        Ok(())
    }

    /// Retain the accepted, root-free meta callback while the match body resumes.
    ///
    /// # Errors
    /// Returns the unchanged owner if the exact probe request no longer qualifies.
    #[doc(hidden)]
    pub fn accept_selected_meta_trace_probe(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
        owner: Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>,
    ) -> Result<(), Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>> {
        let Some(holder) = self.selected_call_trace.as_mut() else {
            return Err(owner);
        };
        if !request.meta_probe
            || holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || holder.pending_emission.is_some()
            || holder.meta_probe_accepted
            || holder.meta_callback.is_some()
        {
            return Err(owner);
        }
        holder.meta_callback = Some(owner);
        holder.meta_probe_accepted = true;
        Ok(())
    }

    /// Inspect only the exact retained probe's scalar acceptance state.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_meta_trace_probe_is_accepted(
        &self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> bool {
        self.selected_call_trace.as_ref().is_some_and(|holder| {
            request.meta_probe
                && holder.generation == request.generation
                && holder.resume_ip == request.resume_ip
                && holder.resume_ip == self.ip
                && holder.meta_probe_accepted
        })
    }

    /// Revalidate the same probe before removing a current breakpoint.
    #[doc(hidden)]
    #[must_use]
    pub fn selected_meta_trace_removal_is_current(
        &self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> bool {
        self.selected_call_trace.as_ref().is_some_and(|holder| {
            request.meta_probe
                && holder.generation == request.generation
                && holder.resume_ip == request.resume_ip
                && holder.resume_ip == self.ip
                && holder.provider_generation == request.provider_generation
                && holder.pending_emission.is_none()
                && !holder.meta_probe_accepted
        })
    }

    /// Retain the displaced row and refresh only this committed status removal.
    #[doc(hidden)]
    pub fn finish_selected_meta_trace_removal(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
        generation: u64,
        retired: dreamvm_trace::registry::MetaTracer,
    ) {
        assert!(self.selected_meta_trace_removal_is_current(request));
        self.selected_call_trace
            .as_mut()
            .expect("qualified meta removal holder")
            .provider_generation = generation;
        self.retain_resident_code_mutation_retirement(ResidentCodeMutationRetirement::MetaTracer(
            retired,
        ));
    }

    /// Move the accepted callback cohort back to the final event holder.
    ///
    /// # Errors
    /// Returns a stale-request refusal without withdrawing the owner.
    #[doc(hidden)]
    pub fn take_selected_meta_trace_callback(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> Result<
        Option<Box<dyn dreamvm_bif_traits::SelectedMetaTraceCallbackOwner>>,
        SelectedCallTraceEmissionFailure,
    > {
        let holder = self
            .selected_call_trace
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if request.meta_probe
            || holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.resume_ip != self.ip
            || holder.pending_emission.is_some()
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        Ok(holder.meta_callback.take())
    }

    /// Restore an unpublished recipe before yielding the exact call boundary.
    #[doc(hidden)]
    pub fn restore_selected_call_trace_emission(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
        destination: dreamvm_trace::registry::SelectedTraceDestination,
        recipe: dreamvm_process::ResidentCallTraceRecipe,
        flags: u32,
    ) -> Result<
        (),
        (
            SelectedCallTraceEmissionFailure,
            dreamvm_process::ResidentCallTraceRecipe,
        ),
    > {
        let Some(holder) = self.selected_call_trace.as_mut() else {
            return Err((SelectedCallTraceEmissionFailure::StaleRequest, recipe));
        };
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.pending_emission.is_some()
        {
            return Err((SelectedCallTraceEmissionFailure::StaleRequest, recipe));
        }
        holder.pending_emission = Some(SelectedCallTracePendingEmission {
            session_id: request.session_id,
            meta_probe: request.meta_probe,
            flags,
            destination,
            recipe,
        });
        Ok(())
    }

    /// Acknowledge publication before permitting the same-IP call to advance.
    #[doc(hidden)]
    pub fn complete_selected_call_trace_emission(
        &mut self,
        request: SelectedCallTraceEmissionRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_mut()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        let holder: &mut SelectedCallTraceEvaluationHolder = holder;
        if holder.generation != request.generation
            || holder.resume_ip != request.resume_ip
            || holder.pending_emission.is_some()
        {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        match &mut holder.purpose {
            SelectedCallTracePurpose::EtsPredicate { .. } => {
                return Err(SelectedCallTraceEmissionFailure::StaleRequest);
            }
            SelectedCallTracePurpose::Entry => {
                holder.next_route = holder
                    .next_route
                    .checked_add(1)
                    .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
            }
            SelectedCallTracePurpose::Return {
                return_to_phase, ..
            } => {
                if *return_to_phase {
                    holder.next_route = holder
                        .next_route
                        .checked_add(1)
                        .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
                    *return_to_phase = false;
                } else {
                    *return_to_phase = true;
                }
            }
        }
        holder.meta_probe_accepted = false;
        holder.workspace = None;
        holder.source_cache = Default::default();
        self.withdraw_selected_meta_callback();
        Ok(())
    }

    /// Drop a failed call boundary so no later retry can publish its event.
    #[doc(hidden)]
    pub fn abort_selected_call_trace_emission(
        &mut self,
        request: &SelectedCallTraceEmissionRequest,
    ) -> Result<(), SelectedCallTraceEmissionFailure> {
        let holder = self
            .selected_call_trace
            .as_ref()
            .ok_or(SelectedCallTraceEmissionFailure::StaleRequest)?;
        if holder.generation != request.generation || holder.resume_ip != request.resume_ip {
            return Err(SelectedCallTraceEmissionFailure::StaleRequest);
        }
        self.clear_selected_call_trace();
        Ok(())
    }
}
