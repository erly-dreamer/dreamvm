//! Original tuple and map consumers under the selected native heap loan.
use super::*;

/// Result of one original scoped term operation, without a second term bank.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "forward the original move-only request without allocating during an escape"
)]
pub enum NativeTermControlResult {
    /// The original process owns the next instruction coordinate.
    Completed { next_ip: usize },
    /// The original request or terminal error escapes without replaying work.
    Pending(InterpError),
    /// A completed map point repeats its original opcode and retained cursor.
    RepeatOriginalOpcode,
    /// Original heap admission requests collection before this instruction.
    HeapCheckPending,
    /// Original budget poll stops at the paid before-instruction source.
    BudgetBeforeInstruction,
    /// Original code epoch poll stops at the paid before-instruction source.
    EpochBeforeInstruction,
    /// The original source and paid phase must continue in ordinary bytecode.
    BeforeInstructionDeopt,
    /// Return continues through the original native terminal publication.
    Return(NativeTermReturnRequest),
    /// A completed external call changed the current bytecode owner or source.
    /// Retire this generated suffix and continue from the published state.
    AfterEffectHandoff {
        /// Preserve a target-entry request created after its caller frame and
        /// current owner were published, so the scheduler can accept it once.
        pending: Option<InterpError>,
    },
}

fn charge_and_poll_term_site<P: SchedulingPolicy>(
    process: &mut ProcessImpl<P>,
    epoch: &std::sync::atomic::AtomicU64,
    site: &dreamvm_native_statepoint::TermControlSite,
    steps: u32,
) -> Result<Option<NativeTermControlResult>, NativeLocalCallEntryRefusal> {
    let debit =
        i32::try_from(site.opcode_debit).map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
    let state = process
        .native_local_call
        .active
        .as_ref()
        .ok_or(NativeLocalCallEntryRefusal::Stale)?;
    let already_paid = match state.paid {
        None => false,
        Some(paid) if state.source == site.source && paid == site.opcode_debit => true,
        Some(_) => return Err(NativeLocalCallEntryRefusal::Publication),
    };
    if !already_paid {
        process.fcalls = process.fcalls.saturating_sub(debit);
    }
    let state = process
        .native_local_call
        .active
        .as_mut()
        .expect("qualified original native holder");
    state.source = site.source;
    state.resume = site.source.offset.index() as u64 + 1;
    state.paid = Some(site.opcode_debit);
    if P::ALLOW_PREEMPTION
        && (P::YieldStrategy::should_yield(process.fcalls)
            || steps >= SLOT_STEP_CAP
            || dreamvm_gc::young_alloc_pressure())
    {
        return Ok(Some(NativeTermControlResult::BudgetBeforeInstruction));
    }
    if site.poll_before_operation
        && epoch.load(std::sync::atomic::Ordering::Acquire) != state.observed
    {
        return Ok(Some(NativeTermControlResult::EpochBeforeInstruction));
    }
    Ok(None)
}

impl<P: SchedulingPolicy> NativeLocalCallLoan<'_, '_, P> {
    /// Consume one exact term-control site under the original process heap loan.
    ///
    /// The caller qualifies its sealed source, poll and debit obligation before
    /// entry. This method neither charges another opcode nor publishes a native
    /// continuation. Pending requests retain the original holder and progress.
    ///
    /// # Errors
    /// Refuses a foreign source, wrong primitive or active semantic barrier
    /// before executing the operation.
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "original site and lender inputs preserve move-only escape custody"
    )]
    fn consume_term_control_site(
        process: &mut ProcessImpl<P>,
        request: &NativeLocalCallEntryRequest,
        published: &mut bool,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        site: &dreamvm_native_statepoint::TermControlSite,
        workspace: &PreparedLexicalSemanticWorkspace,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::TermBuildAtomResolver,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{TermControlFlow, TermControlOperation as Operation};
        let TermControlFlow::Operation {
            operation, failure, ..
        } = site.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let state = process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if *published
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || site.source.function != state.source.function
            || site.source.offset.index() != process.ip
            || !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
            || !lease.belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let owner = request.owner.shared_dispatch_borrow();
        let instruction = owner
            .module()
            .instructions
            .get(process.ip)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        // Validate the complete primitive family before any source or destination
        // mutation. The plan names operations, never supplies alternate operands.
        if !matches!(
            (operation, instruction),
            (Operation::Swap, Instruction::Swap { .. })
                | (Operation::Move, Instruction::Move { .. })
                | (Operation::MapTest, Instruction::IsMap { .. })
                | (
                    Operation::TupleTest,
                    Instruction::IsTuple { .. }
                        | Instruction::TestArity { .. }
                        | Instruction::IsTaggedTuple { .. }
                )
                | (
                    Operation::TupleProjection,
                    Instruction::GetTupleElement { .. }
                )
                | (Operation::MapLookup, Instruction::GetMapElements { .. })
                | (
                    Operation::MapUpdate,
                    Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. }
                )
                | (Operation::TupleConstruction, Instruction::PutTuple { .. })
                | (Operation::HeapCheck, Instruction::TestHeap { .. })
                | (Operation::Return, Instruction::Return)
        ) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if operation == Operation::Return {
            return NativeLocalCallLoan::prepare_paid_term_return_parts(
                process, request, published,
            )
            .map(NativeTermControlResult::Return);
        }
        if let Instruction::TestHeap { heap_need, live } = instruction {
            process.record_gc_live(*live);
            if !dreamvm_gc::request_young_capacity(*heap_need as usize) {
                return Ok(NativeTermControlResult::HeapCheckPending);
            }
            process.ip += 1;
            return Ok(NativeTermControlResult::Completed {
                next_ip: process.ip,
            });
        }
        let execute = |terms: &dreamvm_process::ProcessTermContext<'_>| {
            let mut unrepresented_guard_failure = false;
            let result: Result<(), InterpError> = (|| {
                match instruction {
                    Instruction::Swap { a, b } => {
                        process.swap_resident_register_words(*a, *b)?;
                        process.ip += 1;
                    }
                    Instruction::Move { src, dst } => {
                        let prepared = process.prepare_operand(
                            src,
                            *dst,
                            owner.shared_dispatch_borrow(),
                            process.ip,
                        )?;
                        process.publish_prepared_operand(prepared, *dst)?;
                        process.ip += 1;
                    }
                    Instruction::IsMap { fail, src } => {
                        let passed = with_lexical_operand(
                            src,
                            process,
                            owner.activated_module(),
                            terms,
                            |term| {
                                term.class()
                                    .map(|class| matches!(class, LexicalTermClass::Map { .. }))
                                    .map_err(|_| InterpError::MalformedLexicalOperand)
                            },
                        )?;
                        if !passed && failure.is_none() {
                            unrepresented_guard_failure = true;
                            return Ok(());
                        }
                        process.ip = if passed {
                            process.ip + 1
                        } else {
                            if *fail == Label::NO_FAIL {
                                return Err(InterpError::GuardFailedNoBranch);
                            }
                            resolve_label(owner.module(), *fail)?
                        };
                    }
                    Instruction::IsTuple { fail, src }
                    | Instruction::TestArity { fail, src, .. }
                    | Instruction::IsTaggedTuple { fail, src, .. } => {
                        let passed = with_lexical_operand(
                            src,
                            process,
                            owner.activated_module(),
                            terms,
                            |term| {
                                match instruction {
                            Instruction::IsTaggedTuple { arity, tag, .. } => term.is_tagged_tuple(*arity as usize, owner.atom(*tag)),
                            Instruction::TestArity { arity, .. } => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { arity: actual } if actual == *arity as usize)),
                            _ => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { .. })),
                        }.map_err(|_| InterpError::MalformedLexicalOperand)
                            },
                        )?;
                        if !passed && failure.is_none() {
                            unrepresented_guard_failure = true;
                            return Ok(());
                        }
                        process.ip = if passed {
                            process.ip + 1
                        } else {
                            if *fail == Label::NO_FAIL {
                                return Err(InterpError::GuardFailedNoBranch);
                            }
                            resolve_label(owner.module(), *fail)?
                        };
                    }
                    Instruction::GetTupleElement { src, index, dst } => {
                        process.selected_tuple_element_projection(
                            terms,
                            owner.shared_dispatch_borrow(),
                            src,
                            *index as usize,
                            *dst,
                        )?;
                    }
                    Instruction::GetMapElements { fail, src, pairs } => {
                        match process.selected_get_map_elements(*fail, src, pairs, &owner) {
                            Err(InterpError::GetMapElementsSettlementRequested { request }) => {
                                match process
                                    .try_settle_lexical_get_map_elements(request, terms, lease)
                                {
                                    Ok(result) => result.map_err(InterpError::from)?,
                                    Err(request) => {
                                        return Err(
                                            InterpError::GetMapElementsSettlementRequested {
                                                request,
                                            },
                                        );
                                    }
                                }
                            }
                            result => result?,
                        }
                    }
                    Instruction::PutMapAssoc {
                        fail,
                        src,
                        dst,
                        live,
                        pairs,
                    }
                    | Instruction::PutMapExact {
                        fail,
                        src,
                        dst,
                        live,
                        pairs,
                    } => {
                        let operation = if matches!(instruction, Instruction::PutMapAssoc { .. }) {
                            ResidentMapUpdateOperation::Assoc
                        } else {
                            ResidentMapUpdateOperation::Exact
                        };
                        match process.admit_selected_map_update(
                            operation, *fail, *live, src, *dst, pairs, false, &owner,
                        ) {
                            Err(InterpError::MapUpdateSettlementRequested { request }) => {
                                match process.try_settle_lexical_map_update(request, terms, lease) {
                                    Ok(result) => result.map_err(InterpError::from)?,
                                    Err(request) => {
                                        return Err(InterpError::MapUpdateSettlementRequested {
                                            request,
                                        });
                                    }
                                }
                            }
                            Err(error) => return Err(error),
                            Ok(_) => return Err(MapUpdateSettlementFailure::StaleRequest.into()),
                        }
                    }
                    Instruction::PutTuple { dst, elements } => {
                        if process.resident_stateless_bif.is_some() {
                            return Err(ResidentStatelessBifFailure::StaleRequest.into());
                        }
                        let request = ResidentPutTupleRequest {
                            generation: process
                                .next_resident_stateless_bif_generation
                                .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?,
                            resume_ip: process.ip,
                            destination: *dst,
                            arity: elements.len(),
                        };
                        if !process.try_running_put_tuple(
                            owner.activated_module(),
                            &request,
                            terms,
                            lease,
                            identity_domain,
                            resolve_atom,
                        )? {
                            return Err(InterpError::PutTupleConstructionRequested { request });
                        }
                    }
                    _ => unreachable!("primitive family validated before scoped execution"),
                }
                Ok(())
            })();
            match result {
                Ok(()) if unrepresented_guard_failure => {
                    NativeTermControlResult::BeforeInstructionDeopt
                }
                Ok(())
                    if process.ip == site.source.offset.index()
                        && matches!(operation, Operation::MapLookup | Operation::MapUpdate) =>
                {
                    NativeTermControlResult::RepeatOriginalOpcode
                }
                Ok(()) => NativeTermControlResult::Completed {
                    next_ip: process.ip,
                },
                Err(error) => NativeTermControlResult::Pending(error),
            }
        };
        Ok(execute(terms))
    }
}

/// One sealed term plan borrowed beside its original execution owner.
/// No term values or independent execution state are retained here.
#[doc(hidden)]
pub struct NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P: SchedulingPolicy> {
    original: NativeTermControlOriginal<'scope, 'loan, 'heap, 'dispatch, P>,
    plan: &'plan dreamvm_native_statepoint::TermControlPlan,
    binding: dreamvm_ir::CompilerExecutionBinding<'loan, 'plan>,
}

enum NativeTermControlOriginal<'scope, 'loan, 'heap, 'dispatch, P: SchedulingPolicy> {
    Direct(&'scope mut NativeLocalCallLoan<'loan, 'heap, P>),
    Context(&'scope mut NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>),
}

impl<'scope, 'loan, 'heap, 'dispatch, P: SchedulingPolicy>
    NativeTermControlOriginal<'scope, 'loan, 'heap, 'dispatch, P>
{
    fn with_process<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl<P>, &NativeLocalCallEntryRequest, &mut bool) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        match self {
            Self::Direct(original) => Ok(operation(
                &mut *original.process,
                original.request,
                &mut original.published,
            )),
            Self::Context(original) => original.with_process_state(operation),
        }
    }

    fn with_term_lexical_context<R>(
        &mut self,
        lexical: &mut NativeLocalCallLexical<'_>,
        operation: impl FnOnce(
            &mut ProcessImpl<P>,
            &dreamvm_process::ProcessTermContext<'_>,
            &mut PreparedLexicalSemanticWorkspace,
            &mut bool,
            &mut usize,
            &NativeLocalCallEntryRequest,
            &mut bool,
            &dreamvm_term::SchedulerTermLease,
            &dreamvm_term::VmIdentityDomain,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        match self {
            Self::Direct(original) => original.with_term_lexical_context(lexical, operation),
            Self::Context(original) => original.with_term_lexical_context(operation),
        }
    }

    fn has_dispatcher_context(&self) -> bool {
        matches!(self, Self::Context(_))
    }

    fn dispatch_call_ext(
        &mut self,
        source: dreamvm_ir::InstructionSource,
        success_ip: usize,
        opcode_debit: u32,
    ) -> Result<NativeCallExtDispatchOutcome, NativeLocalCallEntryRefusal> {
        match self {
            Self::Direct(_) => Err(NativeLocalCallEntryRefusal::Stale),
            Self::Context(original) => original.dispatch_call_ext(source, success_ip, opcode_debit),
        }
    }

    fn dispatch_term_operation(
        &mut self,
        source: dreamvm_ir::InstructionSource,
        opcode_debit: u32,
        operation: dreamvm_native_statepoint::TermControlOperation,
        success_ip: Option<usize>,
        failure_ip: Option<usize>,
    ) -> Result<NativeTermOperationDispatchOutcome, NativeLocalCallEntryRefusal> {
        match self {
            Self::Direct(_) => Err(NativeLocalCallEntryRefusal::Stale),
            Self::Context(original) => original.dispatch_term_operation(
                source,
                opcode_debit,
                operation,
                success_ip,
                failure_ip,
            ),
        }
    }
}

impl<'loan, 'heap, P: SchedulingPolicy> NativeLocalCallLoan<'loan, 'heap, P> {
    /// Bind the exact sealed term plan to this original admitted callable.
    ///
    /// # Errors
    /// Refuses a different function or module before any operation effects.
    pub fn with_term_control_plan<'plan, 'dispatch, R>(
        &mut self,
        plan: &'plan dreamvm_native_statepoint::TermControlPlan,
        callback: impl FnOnce(NativeTermControlLoan<'_, 'loan, 'heap, 'dispatch, 'plan, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal>
    where
        'heap: 'dispatch,
        'dispatch: 'loan,
    {
        let request = self.request;
        let binding = plan
            .execution()
            .bind(request.owner.module())
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let function_matches =
            self.process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| {
                    state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source.function == plan.execution().source
                });
        if !function_matches {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(callback(NativeTermControlLoan {
            original: NativeTermControlOriginal::Direct(self),
            plan,
            binding,
        }))
    }
}

impl<'loan, 'dispatch, 'heap, P: SchedulingPolicy>
    NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>
{
    /// Bind the exact plan to the Dispatcher-owned original continuation.
    ///
    /// # Errors
    /// Refuses a different function or stale holder before any site executes.
    pub fn with_term_control_plan<'plan, R>(
        &mut self,
        plan: &'plan dreamvm_native_statepoint::TermControlPlan,
        callback: impl FnOnce(NativeTermControlLoan<'_, 'loan, 'heap, 'dispatch, 'plan, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let request = self.request;
        let binding = plan
            .execution()
            .bind(request.owner.module())
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let function_matches = self.with_process(|process| {
            process
                .native_local_call
                .active
                .as_ref()
                .is_some_and(|state| {
                    state.generation == request.generation
                        && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        && state.source.function == plan.execution().source
                })
        })?;
        if !function_matches {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(callback(NativeTermControlLoan {
            original: NativeTermControlOriginal::Context(self),
            plan,
            binding,
        }))
    }
}

impl<'scope, 'loan, 'heap, 'dispatch, 'plan, P: SchedulingPolicy>
    NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P>
{
    fn request(&self) -> &NativeLocalCallEntryRequest {
        match &self.original {
            NativeTermControlOriginal::Direct(original) => original.request,
            NativeTermControlOriginal::Context(original) => original.request,
        }
    }

    fn published(&self) -> bool {
        match &self.original {
            NativeTermControlOriginal::Direct(original) => original.published,
            NativeTermControlOriginal::Context(original) => original.published,
        }
    }

    fn mark_published(&mut self) {
        match &mut self.original {
            NativeTermControlOriginal::Direct(original) => original.published = true,
            NativeTermControlOriginal::Context(original) => original.published = true,
        }
    }

    fn with_process<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl<P>, &NativeLocalCallEntryRequest, &mut bool) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.original.with_process(operation)
    }

    fn with_term_context<R>(
        &mut self,
        operation: impl FnOnce(&mut ProcessImpl<P>, &dreamvm_process::ProcessTermContext<'_>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        match &mut self.original {
            NativeTermControlOriginal::Direct(original) => original.with_term_context(operation),
            NativeTermControlOriginal::Context(original) => original.with_term_context(operation),
        }
    }

    fn with_term_lexical_context<R>(
        &mut self,
        lexical: &mut NativeLocalCallLexical<'_>,
        operation: impl FnOnce(
            &mut ProcessImpl<P>,
            &dreamvm_process::ProcessTermContext<'_>,
            &mut PreparedLexicalSemanticWorkspace,
            &mut bool,
            &mut usize,
            &NativeLocalCallEntryRequest,
            &mut bool,
            &dreamvm_term::SchedulerTermLease,
            &dreamvm_term::VmIdentityDomain,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        self.original.with_term_lexical_context(lexical, operation)
    }
}

impl<P: SchedulingPolicy> NativeTermControlLoan<'_, '_, '_, '_, '_, P> {
    /// Qualify a helper's exact sealed site and phase before effects.
    ///
    /// The debit and poll arguments are observations of the emitted packet,
    /// never permission to execute or change the original reduction budget.
    ///
    /// # Errors
    /// Refuses mismatched constants, source, cost or current holder identity.
    pub fn qualify_site(
        &mut self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<&dreamvm_native_statepoint::TermControlSite, NativeLocalCallEntryRefusal> {
        let NativeTermControlLoan {
            original,
            plan,
            binding,
        } = self;
        let site = plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        original.with_process(|process, request, published| {
            Self::qualify_site_parts(
                plan,
                binding,
                process,
                request,
                *published,
                ordinal,
                opcode_debit,
                poll_before_operation,
            )
            .map(|_| ())
        })??;
        Ok(site)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "keep sealed site, live request, source binding, and poll proof explicit"
    )]
    fn qualify_site_parts<'plan>(
        plan: &'plan dreamvm_native_statepoint::TermControlPlan,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        process: &ProcessImpl<P>,
        request: &NativeLocalCallEntryRequest,
        published: bool,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<&'plan dreamvm_native_statepoint::TermControlSite, NativeLocalCallEntryRefusal>
    {
        let site = plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let state = process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if site.opcode_debit != opcode_debit
            || site.poll_before_operation != poll_before_operation
            || (if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::BeforeInstructionEscape
            ) {
                opcode_debit != 0 || !matches!(instruction, Instruction::CallOnly { .. })
            } else {
                opcode_debit != P::CostModel::cost(instruction)
            })
            || site.source.offset.index() != process.ip
            || site.source.function != state.source.function
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || published
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(site)
    }
}

impl<P: SchedulingPolicy> NativeTermControlLoan<'_, '_, '_, '_, '_, P> {
    /// Consume one sealed operation with the original charge and poll phase.
    ///
    /// Interruption leaves the paid source in the original native holder. A
    /// completed operation chooses only its sealed source successor; partial
    /// map progress keeps the original opcode cursor instead of replaying it.
    ///
    /// # Errors
    /// Refuses unqualified helper arguments or a workspace barrier before debit.
    ///
    /// # Panics
    /// Panics if a qualified original native holder disappears during its
    /// exclusive operation loan, violating the runtime ownership invariant.
    #[allow(
        clippy::too_many_arguments,
        clippy::result_large_err,
        reason = "original helper inputs and move-only escape custody remain explicit"
    )]
    fn consume_site_with_context(
        plan: &dreamvm_native_statepoint::TermControlPlan,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        process: &mut ProcessImpl<P>,
        request: &NativeLocalCallEntryRequest,
        published: &mut bool,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
        steps: u32,
        epoch: &std::sync::atomic::AtomicU64,
        workspace: &PreparedLexicalSemanticWorkspace,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::TermBuildAtomResolver,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        let site = *Self::qualify_site_parts(
            plan,
            binding,
            process,
            request,
            *published,
            ordinal,
            opcode_debit,
            poll_before_operation,
        )?;
        if !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !lease.belongs_to_vm(identity_domain)
            || !request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if let Some(stop) = charge_and_poll_term_site(process, epoch, &site, steps)? {
            return Ok(stop);
        }
        let result = match NativeLocalCallLoan::consume_term_control_site(
            process,
            request,
            published,
            terms,
            &site,
            workspace,
            lease,
            identity_domain,
            resolve_atom,
        ) {
            Ok(result) => result,
            // Qualification after debit must never masquerade as an unpaid
            // entry refusal. The sole original holder retains that paid source.
            Err(_) => return Ok(NativeTermControlResult::BeforeInstructionDeopt),
        };
        if let NativeTermControlResult::Completed { next_ip } = result {
            let dreamvm_native_statepoint::TermControlFlow::Operation {
                success, failure, ..
            } = site.flow
            else {
                unreachable!("qualified operation site");
            };
            if ![success, failure].into_iter().flatten().any(|ordinal| {
                plan.sites()
                    .get(ordinal as usize)
                    .is_some_and(|next| next.source.offset.index() == next_ip)
            }) {
                // Effects already belong to the original process. Report the
                // original terminal error; never offer before-instruction replay.
                return Ok(NativeTermControlResult::Pending(
                    InterpError::MalformedLexicalOperand,
                ));
            }
            process
                .native_local_call
                .active
                .as_mut()
                .expect("original holder survives fitting completion")
                .paid = None;
            return Ok(NativeTermControlResult::Completed { next_ip });
        }
        // A partial point remains inside the same original opcode. Preserve
        // its paid phase until actual completion or ordinary transfer.
        Ok(result)
    }
}

/// Exact paid original Return, without copying its authoritative X0 result.
#[doc(hidden)]
pub struct NativeTermReturnRequest {
    owner: ExecutionModuleDispatchBorrow,
    generation: core::num::NonZeroU64,
    source: InstructionSource,
}
impl<P: SchedulingPolicy> NativeLocalCallLoan<'_, '_, P> {
    fn prepare_paid_term_return_parts(
        process: &mut ProcessImpl<P>,
        request: &NativeLocalCallEntryRequest,
        published: &mut bool,
    ) -> Result<NativeTermReturnRequest, NativeLocalCallEntryRefusal> {
        let state = process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if *published
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || state.source.offset.index() != process.ip
            || !matches!(
                request
                    .owner
                    .module()
                    .instructions
                    .get(state.source.offset.index()),
                Some(Instruction::Return)
            )
            || state.paid != Some(P::CostModel::cost(&Instruction::Return))
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let request = NativeTermReturnRequest {
            owner: request.owner.shared_dispatch_borrow(),
            generation: state.generation,
            source: state.source,
        };
        *published = true;
        Ok(request)
    }
}
impl<P: SchedulingPolicy> ProcessImpl<P> {
    /// Seat an exact native Return in the original ordinary return continuation.
    ///
    /// X0, other roots and call frames remain in their original banks. The
    /// existing return prologue consumes the already paid instruction once.
    ///
    /// # Errors
    /// Returns the original request on stale source or paid-phase mismatch.
    #[doc(hidden)]
    #[allow(
        clippy::result_large_err,
        reason = "refusal retains original move-only return custody"
    )]
    pub fn install_native_term_return(
        &mut self,
        request: NativeTermReturnRequest,
    ) -> Result<(), NativeTermReturnRequest> {
        let Some(state) = self.native_local_call.active.as_ref() else {
            return Err(request);
        };
        if state.generation != request.generation
            || state.source != request.source
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || self.ip != request.source.offset.index()
            || self.direct_tail_return_pending
            || !matches!(
                request.owner.module().instructions.get(self.ip),
                Some(Instruction::Return)
            )
            || state.paid != Some(P::CostModel::cost(&Instruction::Return))
        {
            return Err(request);
        }
        self.direct_tail_return_pending = true;
        self.native_local_call.active = None;
        Ok(())
    }
}

/// Scalar classification of one original scoped operation's completion.
#[doc(hidden)]
pub enum NativeTermControlStep {
    /// Exact sealed successful successor.
    Success { ordinal: u32 },
    /// Exact sealed original failure successor.
    BranchFailure { ordinal: u32 },
    /// The original request is seated in this invocation's one-shot output.
    Pending,
    /// The original terminal error is seated in the same output.
    Terminal,
    /// Continue the original retained map cursor without another opcode debit.
    RepeatOriginalOpcode,
    /// Return request is seated for the canonical ordinary return consumer.
    Return,
    /// Original budget, step cap or allocation-pressure poll stops the slot.
    Yield,
    /// Original code epoch changed before operation effects.
    Interrupt,
    /// Resume original bytecode at its exact retained before-instruction source.
    BeforeInstructionDeopt,
    /// Retire generated execution after a completed call changed source state.
    AfterEffectHandoff,
}

/// Original one-shot invocation output and caught framework panic.
/// Neither source retires until the scheduler restores its original borrower.
#[doc(hidden)]
#[derive(Default)]
pub struct NativeTermControlInvocationEscape {
    output: Option<NativeTermControlResult>,
    panic: Option<Box<dyn core::any::Any + Send>>,
}
impl NativeTermControlInvocationEscape {
    /// Transfer both original sources to post-borrower settlement exactly once.
    #[allow(
        clippy::type_complexity,
        reason = "normal control and its caught framework panic retain separate original custody"
    )]
    pub fn into_parts(
        self,
    ) -> (
        Option<NativeTermControlResult>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        (self.output, self.panic)
    }
}

/// Actual invocation services borrowed beside the sole original term lender.
/// The one-shot escape keeps original control and panic until owner restoration.
#[doc(hidden)]
pub struct NativeTermControlInvocationScope<
    'services,
    'scope,
    'loan,
    'heap,
    'dispatch,
    'plan,
    P: SchedulingPolicy,
> {
    loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P>,
    lexical: NativeLocalCallLexical<'services>,
    atoms: &'services dreamvm_atom_table::AtomTable,
    escape: NativeTermControlInvocationEscape,
    steps: u32,
    epoch: &'services std::sync::atomic::AtomicU64,
}
impl<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan, P: SchedulingPolicy>
    NativeTermControlInvocationScope<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan, P>
{
    /// Borrow the original call services for one generated invocation.
    ///
    /// # Errors
    /// Refuses a workspace barrier or foreign VM before any effects.
    #[allow(
        clippy::too_many_arguments,
        reason = "the call, workspace, lease and VM authority keep independent borrow contracts"
    )]
    pub fn new(
        loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P>,
        workspace: &'services mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'services mut bool,
        zero_charge_lexical_root_admissions: &'services mut usize,
        lease: &'services SchedulerTermLease,
        identity_domain: &'services dreamvm_term::VmIdentityDomain,
        atoms: &'services dreamvm_atom_table::AtomTable,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        Self::new_with_lexical(
            loan,
            NativeLocalCallLexical::Direct {
                workspace,
                read_used_this_lease,
                zero_charge_lexical_root_admissions,
                lease,
                identity_domain,
            },
            atoms,
            epoch,
        )
    }

    /// Borrow the same context and sole lexical workspace as slot BIF services.
    #[doc(hidden)]
    pub fn new_with_process_bif_context(
        loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P>,
        atoms: &'services dreamvm_atom_table::AtomTable,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        Self::new_with_lexical(loan, NativeLocalCallLexical::Context, atoms, epoch)
    }

    fn new_with_lexical(
        loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'dispatch, 'plan, P>,
        mut lexical: NativeLocalCallLexical<'services>,
        atoms: &'services dreamvm_atom_table::AtomTable,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        let workspace_ready = loan.with_term_lexical_context(
            &mut lexical,
            |process,
             _terms,
             workspace,
             _read_used_this_lease,
             _zero_charge_lexical_root_admissions,
             request,
             _published,
             lease,
             identity_domain| {
                workspace.is_clear()
                    && !workspace.has_instruction_barrier()
                    && lease.belongs_to_vm(identity_domain)
                    && core::ptr::eq(epoch, process.code_load_epoch().as_atomic())
                    && request
                        .owner
                        .activated_module()
                        .belongs_to_vm(identity_domain)
            },
        )?;
        if !workspace_ready {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(Self {
            loan,
            lexical,
            atoms,
            escape: NativeTermControlInvocationEscape::default(),
            steps: 0,
            epoch,
        })
    }

    /// Borrow the original service epoch independently of mutable invocation control.
    #[must_use]
    pub fn code_epoch(&self) -> &'services std::sync::atomic::AtomicU64 {
        self.epoch
    }

    /// Observe whether a code prefix names this exact original sealed plan.
    #[must_use]
    pub fn matches_plan(&self, plan: &dreamvm_native_statepoint::TermControlPlan) -> bool {
        core::ptr::eq(self.loan.plan, plan)
    }

    /// Observe the sealed ordinal at the original current instruction.
    /// This is source metadata, not permission to advance or debit it.
    #[must_use]
    pub fn source_ordinal(&mut self) -> Option<u32> {
        let current_ip = self
            .loan
            .with_process(|process, _request, _published| process.ip)
            .ok()?;
        self.loan
            .plan
            .sites()
            .iter()
            .position(|site| {
                site.source.offset.index() == current_ip
                    && site.source.function == self.loan.plan.execution().source
            })
            .and_then(|ordinal| u32::try_from(ordinal).ok())
    }

    fn stop_at_direct_source(
        &mut self,
        source: InstructionSource,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.loan.with_process(|process, _request, _published| {
            let state = process
                .native_local_call
                .active
                .as_mut()
                .expect("bound original native holder");
            state.source = source;
            state.resume = source.offset.index() as u64 + 1;
            state.paid = Some(0);
        })
    }

    fn advance_original_direct_sources(
        &mut self,
        requested: u32,
    ) -> Result<Option<NativeTermControlResult>, NativeLocalCallEntryRefusal> {
        let requested_source = self
            .loan
            .plan
            .sites()
            .get(requested as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?
            .source;
        while self
            .loan
            .with_process(|process, _request, _published| process.ip)?
            != requested_source.offset.index()
        {
            let source_ip = self
                .loan
                .with_process(|process, _request, _published| process.ip)?;
            let site = self
                .loan
                .plan
                .sites()
                .iter()
                .find(|site| site.source.offset.index() == source_ip)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let dreamvm_native_statepoint::TermControlFlow::Direct(target) = site.flow else {
                return Err(NativeLocalCallEntryRefusal::Publication);
            };
            let source = site.source;
            let successor = self
                .loan
                .plan
                .sites()
                .get(target as usize)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?
                .source;
            let instruction = self
                .loan
                .binding
                .resolve_instruction(source)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if P::CostModel::cost(instruction) != 0 || site.opcode_debit != 0 {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let next_ip = match instruction {
                Instruction::Label { .. } | Instruction::Line { .. } => source_ip + 1,
                Instruction::Jump { label } => resolve_label(self.loan.binding.module(), *label)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
                // Debug markers can execute runtime code. Preserve their exact
                // original source for ordinary dispatch rather than skipping it.
                Instruction::DebugLine { .. } | Instruction::FuncInfo { .. } => source_ip + 1,
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            };
            if successor.offset.index() != next_ip
                || successor.function != source.function
                || successor.offset.index() <= source_ip
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            self.steps = self.steps.saturating_add(1);
            self.stop_at_direct_source(source)?;
            let fcalls = self
                .loan
                .with_process(|process, _request, _published| process.fcalls)?;
            if P::ALLOW_PREEMPTION
                && (P::YieldStrategy::should_yield(fcalls)
                    || self.steps >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure())
            {
                return Ok(Some(NativeTermControlResult::BudgetBeforeInstruction));
            }
            let observed = self.loan.with_process(|process, _request, _published| {
                process
                    .native_local_call
                    .active
                    .as_ref()
                    .expect("bound original native holder")
                    .observed
            })?;
            if self.epoch.load(std::sync::atomic::Ordering::Acquire) != observed {
                return Ok(Some(NativeTermControlResult::EpochBeforeInstruction));
            }
            if matches!(
                instruction,
                Instruction::DebugLine { .. } | Instruction::FuncInfo { .. }
            ) {
                return Ok(Some(NativeTermControlResult::BeforeInstructionDeopt));
            }
            let debugger_entry = self.loan.with_process(|process, _request, _published| {
                process.debugger_entry_pending()
                    || process
                        .resident_stateless_bif
                        .as_ref()
                        .is_some_and(|holder| {
                            holder.resume_ip == source_ip
                                && (holder.site == ResidentStatelessBifSite::NifStartBifIntercept
                                    || holder.target == ResidentBifTarget::RuntimeDebuggerNotify)
                        })
            })?;
            if matches!(instruction, Instruction::Label { .. }) && debugger_entry {
                return Ok(Some(NativeTermControlResult::BeforeInstructionDeopt));
            }
            self.loan.with_process(|process, _request, _published| {
                process.ip = next_ip;
                process
                    .native_local_call
                    .active
                    .as_mut()
                    .expect("bound original native holder")
                    .paid = None;
            })?;
        }
        Ok(None)
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "preserve the original exact-guard loan inputs without a second owner"
    )]
    fn consume_exact_guard_with_context(
        plan: &dreamvm_native_statepoint::TermControlPlan,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        process: &mut ProcessImpl<P>,
        request: &NativeLocalCallEntryRequest,
        terms: &dreamvm_process::ProcessTermContext<'_>,
        workspace: &mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &mut bool,
        zero_charge_lexical_root_admissions: &mut usize,
        site: dreamvm_native_statepoint::TermControlSite,
        epoch: &std::sync::atomic::AtomicU64,
        steps: u32,
        poll: bool,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        if poll {
            if let Some(stop) = charge_and_poll_term_site(process, epoch, &site, steps)? {
                return Ok(stop);
            }
        }
        let owner = request.owner.shared_dispatch_borrow();
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let (fail, a, b, negate) = match instruction {
            Instruction::IsEqExact { fail, a, b } => (*fail, a, b, false),
            Instruction::IsNeExact { fail, a, b } => (*fail, a, b, true),
            _ => return Ok(NativeTermControlResult::BeforeInstructionDeopt),
        };
        let mut context = ProcessBifLexicalSemantics {
            workspace,
            read_used_this_lease,
            zero_charge_lexical_root_admissions,
        };
        let activated_module = owner.activated_module();
        let mut fcalls = process.fcalls;
        let source_ip = process.ip;
        let result = shared_selected_equality(
            process,
            activated_module,
            terms,
            &mut context,
            lease,
            identity_domain,
            a,
            b,
            source_ip,
            &mut fcalls,
            PreparedLexicalSemanticPurpose::ExactEquality,
        );
        process.fcalls = fcalls;
        let equal = match result {
            Ok(equal) => equal,
            Err(error) => return Ok(NativeTermControlResult::Pending(error)),
        };
        let passed = equal != negate;
        let dreamvm_native_statepoint::TermControlFlow::Operation {
            success, failure, ..
        } = site.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if !passed && failure.is_none() {
            return Ok(NativeTermControlResult::BeforeInstructionDeopt);
        }
        let next_ip = if passed {
            process.ip + 1
        } else {
            if fail == Label::NO_FAIL {
                return Ok(NativeTermControlResult::Pending(
                    InterpError::GuardFailedNoBranch,
                ));
            }
            match resolve_label(owner.module(), fail) {
                Ok(ip) => ip,
                Err(error) => return Ok(NativeTermControlResult::Pending(error)),
            }
        };
        if ![success, failure].into_iter().flatten().any(|ordinal| {
            plan.sites()
                .get(ordinal as usize)
                .is_some_and(|next| next.source.offset.index() == next_ip)
        }) {
            return Ok(NativeTermControlResult::Pending(
                InterpError::MalformedLexicalOperand,
            ));
        }
        process.ip = next_ip;
        process
            .native_local_call
            .active
            .as_mut()
            .expect("qualified original guard holder")
            .paid = None;
        Ok(NativeTermControlResult::Completed { next_ip })
    }

    fn invoke_call_ext_site(
        &mut self,
        ordinal: u32,
        site: dreamvm_native_statepoint::TermControlSite,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{TermControlFlow, TermControlOperation};
        let TermControlFlow::Operation {
            operation: TermControlOperation::CallExt,
            success: Some(success),
            failure: None,
        } = site.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let success_ip = self
            .loan
            .plan
            .sites()
            .get(success as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?
            .source
            .offset
            .index();
        if !self.loan.original.has_dispatcher_context() {
            return Ok(NativeTermControlResult::BeforeInstructionDeopt);
        }

        let epoch = self.epoch;
        let steps = self.steps;
        let NativeTermControlLoan {
            original,
            plan,
            binding,
        } = &mut *self.loan;
        let plan = *plan;
        let binding = &*binding;
        let stop = original.with_term_lexical_context(
            &mut self.lexical,
            |process,
             _terms,
             workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             published,
             lease,
             identity_domain| {
                NativeTermControlLoan::<P>::qualify_site_parts(
                    plan,
                    binding,
                    process,
                    request,
                    *published,
                    ordinal,
                    opcode_debit,
                    poll_before_operation,
                )?;
                if !matches!(
                    binding.resolve_instruction(site.source),
                    Some(Instruction::CallExt { .. })
                ) {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                if !workspace.is_clear()
                    || workspace.has_instruction_barrier()
                    || !lease.belongs_to_vm(identity_domain)
                    || !request
                        .owner
                        .activated_module()
                        .belongs_to_vm(identity_domain)
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                charge_and_poll_term_site(process, epoch, &site, steps)
            },
        )??;
        if let Some(stop) = stop {
            return Ok(stop);
        }

        match original.dispatch_call_ext(site.source, success_ip, opcode_debit) {
            Ok(NativeCallExtDispatchOutcome::Completed { next_ip }) => {
                Ok(NativeTermControlResult::Completed { next_ip })
            }
            Ok(NativeCallExtDispatchOutcome::Handoff { pending }) => {
                Ok(NativeTermControlResult::AfterEffectHandoff { pending })
            }
            Ok(NativeCallExtDispatchOutcome::Pending(error)) => {
                Ok(NativeTermControlResult::Pending(error))
            }
            // The exact original source was charged, but a dispatcher admission
            // gate declined before entry. Replay it through ordinary dispatch
            // with that debit still attached to the same source.
            Err(_) => Ok(NativeTermControlResult::BeforeInstructionDeopt),
        }
    }

    fn invoke_dispatcher_operation_site(
        &mut self,
        ordinal: u32,
        site: dreamvm_native_statepoint::TermControlSite,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{TermControlFlow, TermControlOperation};
        let TermControlFlow::Operation {
            operation,
            success,
            failure,
        } = site.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if !matches!(
            operation,
            TermControlOperation::Move
                | TermControlOperation::Allocate
                | TermControlOperation::Deallocate
                | TermControlOperation::IsInteger
                | TermControlOperation::IsGe
                | TermControlOperation::GcBif2
                | TermControlOperation::CallOnly
        ) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if !self.loan.original.has_dispatcher_context() {
            return Ok(NativeTermControlResult::BeforeInstructionDeopt);
        }
        let success_ip = success
            .map(|success| {
                self.loan
                    .plan
                    .sites()
                    .get(success as usize)
                    .map(|site| site.source.offset.index())
                    .ok_or(NativeLocalCallEntryRefusal::Publication)
            })
            .transpose()?;
        let failure_ip = failure
            .map(|failure| {
                self.loan
                    .plan
                    .sites()
                    .get(failure as usize)
                    .map(|site| site.source.offset.index())
                    .ok_or(NativeLocalCallEntryRefusal::Publication)
            })
            .transpose()?;
        if success_ip.is_none()
            || (operation == TermControlOperation::CallOnly
                && (failure_ip.is_some()
                    || success_ip
                        != Some(
                            self.loan
                                .original
                                .with_process(|_process, request, _published| request.entry_ip)?,
                        )))
        {
            return Ok(NativeTermControlResult::BeforeInstructionDeopt);
        }
        let epoch = self.epoch;
        let steps = self.steps;
        let NativeTermControlLoan {
            original,
            plan,
            binding,
        } = &mut *self.loan;
        let plan = *plan;
        let binding = &*binding;
        let stop = original.with_term_lexical_context(
            &mut self.lexical,
            |process,
             _terms,
             workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             published,
             lease,
             identity_domain| {
                NativeTermControlLoan::<P>::qualify_site_parts(
                    plan,
                    binding,
                    process,
                    request,
                    *published,
                    ordinal,
                    opcode_debit,
                    poll_before_operation,
                )?;
                let expected = matches!(
                    (operation, binding.resolve_instruction(site.source)),
                    (TermControlOperation::Move, Some(Instruction::Move { .. }))
                        | (
                            TermControlOperation::Allocate,
                            Some(Instruction::Allocate { .. })
                        )
                        | (
                            TermControlOperation::Deallocate,
                            Some(Instruction::Deallocate { .. })
                        )
                        | (
                            TermControlOperation::IsInteger,
                            Some(Instruction::IsInteger { .. })
                        )
                        | (TermControlOperation::IsGe, Some(Instruction::IsGe { .. }))
                        | (
                            TermControlOperation::GcBif2,
                            Some(Instruction::GcBif2 { .. })
                        )
                        | (
                            TermControlOperation::CallOnly,
                            Some(Instruction::CallOnly { .. })
                        )
                );
                if !expected {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                if !workspace.is_clear()
                    || workspace.has_instruction_barrier()
                    || !lease.belongs_to_vm(identity_domain)
                    || !request
                        .owner
                        .activated_module()
                        .belongs_to_vm(identity_domain)
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                charge_and_poll_term_site(process, epoch, &site, steps)
            },
        )??;
        if let Some(stop) = stop {
            return Ok(stop);
        }
        match original.dispatch_term_operation(
            site.source,
            opcode_debit,
            operation,
            success_ip,
            failure_ip,
        )? {
            NativeTermOperationDispatchOutcome::Completed { next_ip } => {
                Ok(NativeTermControlResult::Completed { next_ip })
            }
            NativeTermOperationDispatchOutcome::Handoff { pending } => {
                Ok(NativeTermControlResult::AfterEffectHandoff { pending })
            }
            NativeTermOperationDispatchOutcome::Pending(error) => {
                Ok(NativeTermControlResult::Pending(error))
            }
            NativeTermOperationDispatchOutcome::Declined => {
                Ok(NativeTermControlResult::BeforeInstructionDeopt)
            }
        }
    }

    /// Consume the exact helper obligation and retain every escaping outcome.
    ///
    /// # Errors
    /// Refuses invalid constants or stale original source before operation effects.
    ///
    /// # Panics
    /// Panics if the exclusively borrowed original native holder disappears.
    pub fn invoke(
        &mut self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<NativeTermControlStep, NativeLocalCallEntryRefusal> {
        if self.escape.output.is_some() || self.escape.panic.is_some() || self.loan.published() {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        if self.loan.plan.read_span(ordinal).is_some() {
            return self.invoke_tuple_read_span(ordinal, opcode_debit, poll_before_operation);
        }
        // Qualify constants before advancing even original zero-cost markers.
        let site = *self
            .loan
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if site.opcode_debit != opcode_debit
            || site.poll_before_operation != poll_before_operation
            || !matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::Operation { .. }
                    | dreamvm_native_statepoint::TermControlFlow::BeforeInstructionEscape
            )
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let result = if let Some(stop) = self.advance_original_direct_sources(ordinal)? {
            stop
        } else {
            if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::BeforeInstructionEscape
            ) {
                self.loan
                    .qualify_site(ordinal, opcode_debit, poll_before_operation)?;
                let epoch = self.epoch;
                let steps = self.steps;
                let stop = self.loan.with_process(|process, _request, _published| {
                    let state = process
                        .native_local_call
                        .active
                        .as_mut()
                        .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                    if state.paid.is_some() {
                        return Err(NativeLocalCallEntryRefusal::Publication);
                    }
                    state.source = site.source;
                    state.resume = site.source.offset.index() as u64 + 1;
                    // This is the unpaid original call, not a completed helper.
                    state.paid = None;
                    let observed = state.observed;
                    let fcalls = process.fcalls;
                    let stop = if P::ALLOW_PREEMPTION
                        && (P::YieldStrategy::should_yield(fcalls)
                            || steps >= SLOT_STEP_CAP
                            || dreamvm_gc::young_alloc_pressure())
                    {
                        NativeTermControlResult::BudgetBeforeInstruction
                    } else if epoch.load(std::sync::atomic::Ordering::Acquire) != observed {
                        NativeTermControlResult::EpochBeforeInstruction
                    } else {
                        NativeTermControlResult::BeforeInstructionDeopt
                    };
                    Ok(stop)
                })??;
                let step = match stop {
                    NativeTermControlResult::BudgetBeforeInstruction => {
                        NativeTermControlStep::Yield
                    }
                    NativeTermControlResult::EpochBeforeInstruction => {
                        NativeTermControlStep::Interrupt
                    }
                    _ => NativeTermControlStep::BeforeInstructionDeopt,
                };
                self.escape.output = Some(stop);
                return Ok(step);
            }
            self.steps = self.steps.saturating_add(1);
            if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::Operation {
                    operation: dreamvm_native_statepoint::TermControlOperation::CallExt,
                    ..
                }
            ) {
                self.invoke_call_ext_site(ordinal, site, opcode_debit, poll_before_operation)
            } else if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::Operation {
                    operation: dreamvm_native_statepoint::TermControlOperation::Allocate
                        | dreamvm_native_statepoint::TermControlOperation::Deallocate
                        | dreamvm_native_statepoint::TermControlOperation::IsInteger
                        | dreamvm_native_statepoint::TermControlOperation::IsGe
                        | dreamvm_native_statepoint::TermControlOperation::GcBif2
                        | dreamvm_native_statepoint::TermControlOperation::CallOnly,
                    ..
                }
            ) || (matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::Operation {
                    operation: dreamvm_native_statepoint::TermControlOperation::Move,
                    ..
                }
            ) && self.loan.original.has_dispatcher_context())
            {
                self.invoke_dispatcher_operation_site(
                    ordinal,
                    site,
                    opcode_debit,
                    poll_before_operation,
                )
            } else if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::Operation {
                    operation: dreamvm_native_statepoint::TermControlOperation::ExactEqualityGuard,
                    ..
                }
            ) {
                let epoch = self.epoch;
                let steps = self.steps;
                let NativeTermControlLoan {
                    original,
                    plan,
                    binding,
                } = &mut *self.loan;
                let plan = *plan;
                let binding = &*binding;
                original.with_term_lexical_context(
                    &mut self.lexical,
                    |process,
                     terms,
                     workspace,
                     read_used,
                     zero_charge_lexical_root_admissions,
                     request,
                     published,
                     lease,
                     identity_domain| {
                        NativeTermControlLoan::qualify_site_parts(
                            plan,
                            binding,
                            process,
                            request,
                            *published,
                            ordinal,
                            opcode_debit,
                            poll_before_operation,
                        )?;
                        Self::consume_exact_guard_with_context(
                            plan,
                            binding,
                            process,
                            request,
                            terms,
                            workspace,
                            read_used,
                            zero_charge_lexical_root_admissions,
                            site,
                            epoch,
                            steps,
                            true,
                            lease,
                            identity_domain,
                        )
                    },
                )?
            } else {
                let epoch = self.epoch;
                let steps = self.steps;
                let atoms = self.atoms;
                let NativeTermControlLoan {
                    original,
                    plan,
                    binding,
                } = &mut *self.loan;
                let plan = *plan;
                let binding = &*binding;
                original.with_term_lexical_context(
                    &mut self.lexical,
                    |process,
                     terms,
                     workspace,
                     _read_used,
                     _zero_charge_lexical_root_admissions,
                     request,
                     published,
                     lease,
                     identity_domain| {
                        NativeTermControlLoan::consume_site_with_context(
                            plan,
                            binding,
                            process,
                            request,
                            published,
                            terms,
                            ordinal,
                            opcode_debit,
                            poll_before_operation,
                            steps,
                            epoch,
                            workspace,
                            lease,
                            identity_domain,
                            |atom: erly_symbols::Atom| atoms.intern(atom.as_str()),
                        )
                    },
                )?
            }?
        };
        let step = match &result {
            NativeTermControlResult::Completed { next_ip } => {
                let dreamvm_native_statepoint::TermControlFlow::Operation {
                    success, failure, ..
                } = site.flow
                else {
                    unreachable!("operation obligation checked before execution");
                };
                let names = |ordinal: u32| {
                    self.loan
                        .plan
                        .sites()
                        .get(ordinal as usize)
                        .is_some_and(|site| site.source.offset.index() == *next_ip)
                };
                if let Some(ordinal) = success.filter(|ordinal| names(*ordinal)) {
                    return Ok(NativeTermControlStep::Success { ordinal });
                }
                if let Some(ordinal) = failure.filter(|ordinal| names(*ordinal)) {
                    return Ok(NativeTermControlStep::BranchFailure { ordinal });
                }
                unreachable!("original completion was checked against its sealed successors");
            }
            NativeTermControlResult::RepeatOriginalOpcode => {
                return Ok(NativeTermControlStep::RepeatOriginalOpcode);
            }
            NativeTermControlResult::Pending(error) => {
                if matches!(
                    site.flow,
                    dreamvm_native_statepoint::TermControlFlow::Operation {
                        operation: dreamvm_native_statepoint::TermControlOperation::CallExt
                            | dreamvm_native_statepoint::TermControlOperation::Move
                            | dreamvm_native_statepoint::TermControlOperation::Allocate
                            | dreamvm_native_statepoint::TermControlOperation::Deallocate
                            | dreamvm_native_statepoint::TermControlOperation::IsInteger
                            | dreamvm_native_statepoint::TermControlOperation::IsGe
                            | dreamvm_native_statepoint::TermControlOperation::GcBif2
                            | dreamvm_native_statepoint::TermControlOperation::CallOnly,
                        ..
                    }
                ) || matches!(
                    error,
                    InterpError::MapUpdateSettlementRequested { .. }
                        | InterpError::GetMapElementsSettlementRequested { .. }
                        | InterpError::PutTupleConstructionRequested { .. }
                        | InterpError::TupleElementProjectionRequested { .. }
                        | InterpError::OperandMaterializationRequested { .. }
                        | InterpError::LexicalSemanticService { .. }
                        | InterpError::LexicalSemanticRootRequested { .. }
                        | InterpError::LexicalSemanticWorkspaceRequested { .. }
                ) {
                    NativeTermControlStep::Pending
                } else {
                    NativeTermControlStep::Terminal
                }
            }
            NativeTermControlResult::Return(_) => NativeTermControlStep::Return,
            NativeTermControlResult::AfterEffectHandoff { .. } => {
                NativeTermControlStep::AfterEffectHandoff
            }
            NativeTermControlResult::BudgetBeforeInstruction => NativeTermControlStep::Yield,
            NativeTermControlResult::EpochBeforeInstruction => NativeTermControlStep::Interrupt,
            NativeTermControlResult::HeapCheckPending
            | NativeTermControlResult::BeforeInstructionDeopt => {
                NativeTermControlStep::BeforeInstructionDeopt
            }
        };
        self.escape.output = Some(result);
        Ok(step)
    }

    /// Consume the sealed tagged-tuple, heap-check and child-read success span.
    ///
    /// Each original instruction polls and publishes in source order. A heap
    /// miss drops the immutable read loan before handing its exact source back
    /// to ordinary dispatch. Success names the sealed successor after the read.
    ///
    /// # Errors
    /// Refuses a different span or source before its first operation effects.
    ///
    /// # Panics
    /// Panics if the exclusively borrowed original native holder disappears.
    #[allow(
        clippy::too_many_lines,
        clippy::result_large_err,
        reason = "one ordered original read span retains move-only escape custody"
    )]
    pub fn invoke_tuple_read_span(
        &mut self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<NativeTermControlStep, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::TermControlFlow;
        let workspace_ready = self.loan.with_term_lexical_context(
            &mut self.lexical,
            |_process,
             _terms,
             workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             _published,
             lease,
             identity_domain| {
                workspace.is_clear()
                    && !workspace.has_instruction_barrier()
                    && lease.belongs_to_vm(identity_domain)
                    && request
                        .owner
                        .activated_module()
                        .belongs_to_vm(identity_domain)
            },
        )?;
        if self.escape.output.is_some()
            || self.escape.panic.is_some()
            || self.loan.published()
            || !workspace_ready
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let span = *self
            .loan
            .plan
            .read_span(ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let first = *self
            .loan
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let TermControlFlow::Operation {
            success: Some(heap_ordinal),
            failure,
            ..
        } = first.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let heap = *self
            .loan
            .plan
            .sites()
            .get(heap_ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let TermControlFlow::Operation {
            success: Some(read_ordinal),
            ..
        } = heap.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let read = *self
            .loan
            .plan
            .sites()
            .get(read_ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let TermControlFlow::Operation {
            success: Some(next_ordinal),
            ..
        } = read.flow
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if span.start != ordinal
            || span.heap != heap_ordinal
            || span.projection != read_ordinal
            || span.terminal_success != next_ordinal
            || span.guard_failure != failure
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let instruction = |site: &dreamvm_native_statepoint::TermControlSite| {
            self.loan
                .binding
                .resolve_instruction(site.source)
                .ok_or(NativeLocalCallEntryRefusal::Publication)
        };
        let Instruction::IsTaggedTuple {
            fail,
            src: Operand::Register(source),
            arity,
            tag,
        } = instruction(&first)?
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let Instruction::TestHeap { heap_need, live } = instruction(&heap)? else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let Instruction::GetTupleElement {
            src: Operand::Register(read_source),
            index,
            dst,
        } = instruction(&read)?
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if source != read_source
            || heap.source.offset.index() != first.source.offset.index() + 1
            || read.source.offset.index() != heap.source.offset.index() + 1
            || self
                .loan
                .plan
                .sites()
                .get(next_ordinal as usize)
                .is_none_or(|next| next.source.offset.index() != read.source.offset.index() + 1)
            || [first, heap, read].iter().any(|site| {
                site.source.function != first.source.function
                    || !site.poll_before_operation
                    || site.opcode_debit != 0
                    || self
                        .loan
                        .binding
                        .resolve_instruction(site.source)
                        .is_none_or(|actual| P::CostModel::cost(actual) != site.opcode_debit)
            })
            || first.opcode_debit != opcode_debit
            || first.poll_before_operation != poll_before_operation
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (fail, source, arity, tag, heap_need, live, index, destination) = (
            *fail, *source, *arity, *tag, *heap_need, *live, *index, *dst,
        );
        if let Some(stop) = self.advance_original_direct_sources(ordinal)? {
            let step = match stop {
                NativeTermControlResult::BudgetBeforeInstruction => NativeTermControlStep::Yield,
                NativeTermControlResult::EpochBeforeInstruction => NativeTermControlStep::Interrupt,
                _ => NativeTermControlStep::BeforeInstructionDeopt,
            };
            self.escape.output = Some(stop);
            return Ok(step);
        }
        self.loan
            .qualify_site(ordinal, opcode_debit, poll_before_operation)?;
        let owner = self.loan.request().owner.shared_dispatch_borrow();
        let epoch = self.epoch;
        self.steps = self.steps.saturating_add(1);
        let word = {
            let steps = self.steps;
            let word = self.loan.with_process(|process, _request, _published| {
                if let Some(stop) = charge_and_poll_term_site(process, epoch, &first, steps)? {
                    return Ok(Err(stop));
                }
                let word = match source {
                    Register::X(index) if usize::from(index) < X_REG_COUNT => process
                        .x_regs
                        .get(usize::from(index))
                        .copied()
                        .unwrap_or(process.nil_word),
                    Register::Y(index) if usize::from(index) < process.y_top => {
                        process.y_stack[process.y_top - 1 - usize::from(index)]
                    }
                    _ => {
                        return Ok(Err(NativeTermControlResult::Pending(
                            InterpError::RegisterOutOfBounds { reg: source },
                        )));
                    }
                };
                Ok(Ok(word))
            })??;
            match word {
                Err(stop) => {
                    let step = match stop {
                        NativeTermControlResult::BudgetBeforeInstruction => {
                            NativeTermControlStep::Yield
                        }
                        NativeTermControlResult::EpochBeforeInstruction => {
                            NativeTermControlStep::Interrupt
                        }
                        _ => NativeTermControlStep::Terminal,
                    };
                    self.escape.output = Some(stop);
                    return Ok(step);
                }
                Ok(word) => word,
            }
        };
        let steps = &mut self.steps;
        let result = self.loan.with_term_context(|process, terms| {
            let mut result: Option<Result<(u32, Option<NativeTermControlResult>), InterpError>> =
                None;
            if terms
                .with_term_ref(word, &mut |term: dreamvm_term::RegionSetTermRef<'_>| {
                    result = Some((|| -> Result<_, InterpError> {
                        if !term
                            .is_tagged_tuple(arity as usize, owner.atom(tag))
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            if failure.is_none() {
                                return Ok((
                                    ordinal,
                                    Some(NativeTermControlResult::BeforeInstructionDeopt),
                                ));
                            }
                            if fail == Label::NO_FAIL {
                                return Err(InterpError::GuardFailedNoBranch);
                            }
                            process.ip = resolve_label(owner.module(), fail)?;
                            process
                                .native_local_call
                                .active
                                .as_mut()
                                .expect("original native holder")
                                .paid = None;
                            return Ok((
                                failure.ok_or(InterpError::MalformedLexicalOperand)?,
                                None,
                            ));
                        }
                        process.ip += 1;
                        process
                            .native_local_call
                            .active
                            .as_mut()
                            .expect("original native holder")
                            .paid = None;
                        *steps = steps.saturating_add(1);
                        if let Some(stop) = charge_and_poll_term_site(process, epoch, &heap, *steps)
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            return Ok((heap_ordinal, Some(stop)));
                        }
                        process.record_gc_live(live);
                        if !dreamvm_gc::request_young_capacity(heap_need as usize) {
                            return Ok((
                                heap_ordinal,
                                Some(NativeTermControlResult::HeapCheckPending),
                            ));
                        }
                        process.ip += 1;
                        process
                            .native_local_call
                            .active
                            .as_mut()
                            .expect("original native holder")
                            .paid = None;
                        *steps = steps.saturating_add(1);
                        if let Some(stop) = charge_and_poll_term_site(process, epoch, &read, *steps)
                            .map_err(|_| InterpError::MalformedLexicalOperand)?
                        {
                            return Ok((read_ordinal, Some(stop)));
                        }
                        let prepared_destination =
                            process.reserve_operand_destination(destination)?;
                        let continuation_ip = process
                            .ip
                            .checked_add(1)
                            .ok_or(TupleElementProjectionFailure::DestinationReservation)?;
                        let mut output = process.nil_word;
                        match term.project_tuple_element_into(index as usize, &mut output) {
                        Ok(true) => {}
                        Ok(false) => {
                            return Err(ProcessImpl::<P>::tuple_element_source_error(false));
                        }
                        Err(
                            dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                                ..
                            },
                        ) => return Err(ProcessImpl::<P>::tuple_element_source_error(true)),
                        Err(_) => return Err(InterpError::MalformedLexicalOperand),
                    }
                        process.commit_tuple_element_projection(
                            PreparedTupleElementProjectionTarget {
                                continuation_ip,
                                prepared_destination,
                                _thread_bound: core::marker::PhantomData,
                            },
                            output,
                        );
                        process
                            .native_local_call
                            .active
                            .as_mut()
                            .expect("original native holder")
                            .paid = None;
                        Ok((next_ordinal, None))
                    })());
                })
                .is_err()
            {
                return Err(InterpError::MalformedLexicalOperand);
            }
            result.unwrap_or(Err(InterpError::MalformedLexicalOperand))
        })?;
        match result {
            Ok((terminal, None)) if failure == Some(terminal) => {
                Ok(NativeTermControlStep::BranchFailure { ordinal: terminal })
            }
            Ok((terminal, None)) => Ok(NativeTermControlStep::Success { ordinal: terminal }),
            Ok((_, Some(stop))) => {
                let step = match stop {
                    NativeTermControlResult::BudgetBeforeInstruction => {
                        NativeTermControlStep::Yield
                    }
                    NativeTermControlResult::EpochBeforeInstruction => {
                        NativeTermControlStep::Interrupt
                    }
                    _ => NativeTermControlStep::BeforeInstructionDeopt,
                };
                self.escape.output = Some(stop);
                Ok(step)
            }
            Err(error) => {
                self.escape.output = Some(NativeTermControlResult::Pending(error));
                Ok(NativeTermControlStep::Terminal)
            }
        }
    }

    /// Retain the exact caught framework panic without retiring normal output.
    ///
    /// # Errors
    /// Returns the unchanged payload if a panic is already retained. The closed
    /// generated helper exits on its first catch and cannot submit another.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged caught framework payload"
    )]
    pub fn retain_framework_panic(
        &mut self,
        payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        if self.escape.panic.is_some() {
            return Err(payload);
        }
        self.escape.panic = Some(payload);
        Ok(())
    }

    /// Transfer original control and panic together after generated execution stops.
    #[must_use]
    pub fn take_output(&mut self) -> Option<NativeTermControlInvocationEscape> {
        if self.escape.output.is_none() && self.escape.panic.is_none() {
            return None;
        }
        self.loan.mark_published();
        Some(core::mem::take(&mut self.escape))
    }
}

/// Four borrowed scalar shadows published by the mixed-loop lender.
///
/// The ABI carries these values as signed integers and a presence mask. It
/// never carries a term word, register pointer, or duplicate process owner.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeMixedScalarLoopFrame {
    /// Exact current source ordinal.
    pub source_ordinal: u32,
    /// Original debit attached to the current source when `paid_present`.
    pub paid_debit: u32,
    /// Whether the current source debit is already applied.
    pub paid_present: bool,
    /// Completed original source attempts before `source_ordinal`.
    pub slot_steps: u32,
    /// Original process reductions after any paid debit.
    pub fcalls: i32,
    /// Current young-generation allocation pressure observation.
    pub young_pressure: bool,
    /// Original Dispatcher preemption gate combined with policy support.
    pub yield_enabled: bool,
    /// Physical Y-top baseline captured at invocation entry.
    pub base_y_top: u64,
    /// Physical stack-word baseline captured at invocation entry.
    pub base_stack_words: u64,
    /// Valid Small values in X0, X1, Y0, Y1 order.
    pub small_mask: u32,
    /// Scalar shadows in X0, X1, Y0, Y1 order.
    pub small: [i64; 4],
}

/// Exact before-instruction reason reported by the generated source loop.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum NativeMixedScalarLoopExit {
    /// Leave the current source to ordinary bytecode.
    Deopt = 0,
    /// Leave through the original Dispatcher budget and signal path.
    Budget = 1,
    /// Leave because an exact required code-epoch poll changed.
    Epoch = 2,
}

impl TryFrom<u32> for NativeMixedScalarLoopExit {
    type Error = NativeLocalCallEntryRefusal;

    fn try_from(value: u32) -> Result<Self, Self::Error> {
        match value {
            0 => Ok(Self::Deopt),
            1 => Ok(Self::Budget),
            2 => Ok(Self::Epoch),
            _ => Err(NativeLocalCallEntryRefusal::Publication),
        }
    }
}

/// Original interpreter and Dispatcher custody for one mixed scalar loop.
///
/// Scalar instructions execute in generated code with typed `Small` shadows.
/// Canonical frame operations and external calls are published through the
/// same live Dispatcher that admitted the original call. The generated side
/// has no retained term bank or independent reduction authority.
#[doc(hidden)]
pub struct NativeMixedScalarLoopInvocationScope<
    'services,
    'scope,
    'loan,
    'heap,
    'dispatch,
    'plan,
    P: SchedulingPolicy,
> {
    inner: NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        P,
    >,
    plan: &'plan dreamvm_native_statepoint::MixedScalarLoopPlan,
    observed_epoch: u64,
    base_y_top: u64,
    base_stack_words: u64,
    anchor: Option<u32>,
}

impl<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan, P: SchedulingPolicy>
    NativeMixedScalarLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        P,
    >
{
    /// Create the adapter over the exact accepted call and live slot context.
    ///
    /// # Errors
    /// Refuses a different source plan, absent Dispatcher, or stale owner.
    pub fn new_with_process_bif_context(
        loan: &'services mut NativeTermControlLoan<
            'scope,
            'loan,
            'heap,
            'dispatch,
            'plan,
            P,
        >,
        plan: &'plan dreamvm_native_statepoint::MixedScalarLoopPlan,
        atoms: &'services dreamvm_atom_table::AtomTable,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        if !core::ptr::eq(loan.plan, plan.term_control())
            || loan.plan.sites().len() != plan.sites().len()
            || loan.plan.sites().iter().zip(plan.sites()).any(|(term, mixed)| {
                term.source != mixed.source
            })
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let inner = NativeTermControlInvocationScope::new_with_process_bif_context(
            loan, atoms, epoch,
        )?;
        let (base_y_top, base_stack_words, observed_epoch) = inner
            .loan
            .with_process(|process, request, published| {
                let state = process
                    .native_local_call
                    .active
                    .as_ref()
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                if *published
                    || state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source.function != plan.term_control().execution().source
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                Ok((process.y_top, process.stack_words, state.observed))
            })??;
        let (base_y_top, base_stack_words) = (
            u64::try_from(base_y_top).map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
            u64::try_from(base_stack_words)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?,
        );
        Ok(Self {
            inner,
            plan,
            observed_epoch,
            base_y_top,
            base_stack_words,
            anchor: None,
        })
    }

    /// Whether this lender owns the exact mixed source and term plan pair.
    #[must_use]
    pub fn matches_plan(
        &self,
        plan: &dreamvm_native_statepoint::MixedScalarLoopPlan,
    ) -> bool {
        core::ptr::eq(self.plan, plan)
            && self.inner.matches_plan(plan.term_control())
    }

    /// Captured epoch for the original accepted callable generation.
    #[must_use]
    pub const fn observed_epoch(&self) -> u64 {
        self.observed_epoch
    }

    /// Borrow the original code epoch for generated acquire polls.
    #[must_use]
    pub fn code_epoch(&self) -> &'services std::sync::atomic::AtomicU64 {
        self.inner.code_epoch()
    }

    /// Seed scalar shadows and exact scheduler accounting at an original site.
    ///
    /// # Errors
    /// Refuses a stale source, invalid frame, or non-Dispatcher invocation.
    pub fn entry_state(
        &mut self,
        ordinal: u32,
    ) -> Result<NativeMixedScalarLoopFrame, NativeLocalCallEntryRefusal> {
        let mixed = *self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let term = *self
            .plan
            .term_control()
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if mixed.source != term.source {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (slot_steps, preemptible) = self.context_dispatch_state()?;
        let entry = self.inner.loan.with_term_lexical_context(
            &mut self.inner.lexical,
            |process,
             terms,
             _workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             published,
             _lease,
             _identity_domain| {
            let state = process
                .native_local_call
                .active
                .as_ref()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            if *published
                || state.generation != request.generation
                || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                || process.ip != mixed.source.offset.index()
                || state.source != mixed.source
                || state.observed != self.observed_epoch
            {
                return Err(NativeLocalCallEntryRefusal::Stale);
            }
            if !mixed_frame_matches(
                process.y_top,
                process.stack_words,
                self.base_y_top,
                self.base_stack_words,
                mixed.frame_before,
            ) {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let mut small = [0; 4];
            let mask = project_small_shadows(process, terms, mixed.initialized_before, &mut small)?;
            Ok((state.paid, process.fcalls, mask, small))
        },
        )??;
        self.anchor = Some(ordinal);
        Ok(NativeMixedScalarLoopFrame {
            source_ordinal: ordinal,
            paid_debit: entry.0.unwrap_or(0),
            paid_present: entry.0.is_some(),
            slot_steps,
            fcalls: entry.1,
            young_pressure: dreamvm_gc::young_alloc_pressure(),
            yield_enabled: preemptible && P::ALLOW_PREEMPTION,
            base_y_top: self.base_y_top,
            base_stack_words: self.base_stack_words,
            small_mask: entry.2,
            small: entry.3,
        })
    }

    /// Publish an already charged canonical source through the original slot.
    ///
    /// The generated loop owns the source's debit, step increment, budget
    /// poll, and required epoch acquire. This callback materializes typed
    /// Small shadows, attaches that exact paid phase, and invokes only the
    /// original Dispatcher operation once.
    ///
    /// # Errors
    /// Refuses an invalid source, paid receipt, frame, or owner before effects.
    pub fn dispatch_prepaid_source(
        &mut self,
        ordinal: u32,
        is_call_ext: bool,
        frame: &mut NativeMixedScalarLoopFrame,
    ) -> Result<NativeTermControlStep, NativeLocalCallEntryRefusal> {
        let site = *self
            .plan
            .term_control()
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let mixed = *self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if mixed.source != site.source
            || frame.source_ordinal != ordinal
            || !frame.paid_present
            || frame.paid_debit != site.opcode_debit
            || frame.base_y_top != self.base_y_top
            || frame.base_stack_words != self.base_stack_words
            || frame.small_mask & !0x0f != 0
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let source_steps = frame.slot_steps.saturating_add(1);
        let (operation, success_ip, failure_ip) = match site.flow {
            dreamvm_native_statepoint::TermControlFlow::Operation {
                operation,
                success,
                failure,
            } => {
                if matches!(operation, dreamvm_native_statepoint::TermControlOperation::CallExt)
                    != is_call_ext
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                let success_ip = success
                    .map(|target| {
                        self.plan
                            .term_control()
                            .sites()
                            .get(target as usize)
                            .map(|site| site.source.offset.index())
                            .ok_or(NativeLocalCallEntryRefusal::Publication)
                    })
                    .transpose()?;
                let failure_ip = failure
                    .map(|target| {
                        self.plan
                            .term_control()
                            .sites()
                            .get(target as usize)
                            .map(|site| site.source.offset.index())
                            .ok_or(NativeLocalCallEntryRefusal::Publication)
                    })
                    .transpose()?;
                (operation, success_ip, failure_ip)
            }
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        let expected_yield = P::ALLOW_PREEMPTION && self.context_dispatch_state()?.1;
        if frame.yield_enabled != expected_yield
            || frame.slot_steps < self.context_dispatch_state()?.0
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let current_ready = self.inner.loan.with_term_lexical_context(
            &mut self.inner.lexical,
            |process,
             terms,
             workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             published,
             lease,
             identity_domain| {
                let state = process
                    .native_local_call
                    .active
                    .as_ref()
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                if *published
                    || state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source.function != site.source.function
                    || state.observed != self.observed_epoch
                    || !workspace.is_clear()
                    || workspace.has_instruction_barrier()
                    || !lease.belongs_to_vm(identity_domain)
                    || !request
                        .owner
                        .activated_module()
                        .belongs_to_vm(identity_domain)
                    || !mixed_frame_matches(
                        process.y_top,
                        process.stack_words,
                        self.base_y_top,
                        self.base_stack_words,
                        mixed.frame_before,
                    )
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                if frame.small_mask & !initialized_small_mask(mixed.initialized_before) != 0 {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                if let Some(current) = state.paid
                    && current != site.opcode_debit
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                materialize_small_shadows(process, terms, frame.small_mask, frame.small)?;
                process.ip = site.source.offset.index();
                process.fcalls = frame.fcalls;
                let state = process
                    .native_local_call
                    .active
                    .as_mut()
                    .expect("qualified original mixed-loop holder");
                state.source = site.source;
                state.resume = site.source.offset.index() as u64 + 1;
                state.paid = Some(site.opcode_debit);
                Ok(())
            },
        )??;
        let _ = current_ready;
        if source_steps < self.context_dispatch_state()?.0 {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        self.set_context_slot_steps(source_steps)?;

        let result = if is_call_ext {
            let Some(success_ip) = success_ip else {
                return Err(NativeLocalCallEntryRefusal::Publication);
            };
            match self
                .inner
                .loan
                .original
                .dispatch_call_ext(site.source, success_ip, site.opcode_debit)?
            {
                NativeCallExtDispatchOutcome::Completed { next_ip } => {
                    NativeTermControlResult::Completed { next_ip }
                }
                NativeCallExtDispatchOutcome::Handoff { pending } => {
                    NativeTermControlResult::AfterEffectHandoff { pending }
                }
                NativeCallExtDispatchOutcome::Pending(error) => {
                    NativeTermControlResult::Pending(error)
                }
            }
        } else if operation
            == dreamvm_native_statepoint::TermControlOperation::ExactEqualityGuard
        {
            let epoch = self.inner.epoch;
            let NativeTermControlLoan {
                original,
                plan,
                binding,
            } = &mut *self.inner.loan;
            let plan = *plan;
            let binding = &*binding;
            original.with_term_lexical_context(
                &mut self.inner.lexical,
                |process,
                 terms,
                 workspace,
                 read_used,
                 zero_charge_lexical_root_admissions,
                 request,
                 published,
                 lease,
                 identity_domain| {
                    NativeTermControlLoan::<P>::qualify_site_parts(
                        plan,
                        binding,
                        process,
                        request,
                        *published,
                        ordinal,
                        site.opcode_debit,
                        site.poll_before_operation,
                    )?;
                    if !workspace.is_clear()
                        || workspace.has_instruction_barrier()
                        || !lease.belongs_to_vm(identity_domain)
                        || !request
                            .owner
                            .activated_module()
                            .belongs_to_vm(identity_domain)
                    {
                        return Err(NativeLocalCallEntryRefusal::Stale);
                    }
                    NativeTermControlInvocationScope::<'_, '_, '_, '_, '_, '_, P>::consume_exact_guard_with_context(
                        plan,
                        binding,
                        process,
                        request,
                        terms,
                        workspace,
                        read_used,
                        zero_charge_lexical_root_admissions,
                        site,
                        epoch,
                        source_steps,
                        false,
                        lease,
                        identity_domain,
                    )
                },
                )??
        } else if !matches!(
            operation,
            dreamvm_native_statepoint::TermControlOperation::Move
                | dreamvm_native_statepoint::TermControlOperation::Allocate
                | dreamvm_native_statepoint::TermControlOperation::Deallocate
                | dreamvm_native_statepoint::TermControlOperation::IsInteger
                | dreamvm_native_statepoint::TermControlOperation::IsGe
                | dreamvm_native_statepoint::TermControlOperation::GcBif2
                | dreamvm_native_statepoint::TermControlOperation::CallOnly
        ) {
            NativeTermControlResult::BeforeInstructionDeopt
        } else {
            match self.inner.loan.original.dispatch_term_operation(
                site.source,
                site.opcode_debit,
                operation,
                success_ip,
                failure_ip,
            )? {
                NativeTermOperationDispatchOutcome::Completed { next_ip } => {
                    NativeTermControlResult::Completed { next_ip }
                }
                NativeTermOperationDispatchOutcome::Handoff { pending } => {
                    NativeTermControlResult::AfterEffectHandoff { pending }
                }
                NativeTermOperationDispatchOutcome::Pending(error) => {
                    NativeTermControlResult::Pending(error)
                }
                NativeTermOperationDispatchOutcome::Declined => {
                    NativeTermControlResult::BeforeInstructionDeopt
                }
            }
        };
        let step = self.finish_site_result(site, result)?;
        if let Some(next_ordinal) = match step {
            NativeTermControlStep::Success { ordinal }
            | NativeTermControlStep::BranchFailure { ordinal } => Some(ordinal),
            _ => None,
        } {
            let (success, failure) = match site.flow {
                dreamvm_native_statepoint::TermControlFlow::Operation {
                    success, failure, ..
                } => (success, failure),
                _ => return Err(NativeLocalCallEntryRefusal::Publication),
            };
            let target = if success == Some(next_ordinal) {
                mixed.success
            } else if failure == Some(next_ordinal) {
                mixed.failure
            } else {
                None
            }
            .filter(|target| target.ordinal == next_ordinal)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let refreshed = self.refresh_successor(next_ordinal, target, source_steps)?;
            *frame = refreshed;
            self.anchor = Some(next_ordinal);
        }
        Ok(step)
    }

    /// Publish an exact before-instruction phase and stop generated execution.
    ///
    /// # Errors
    /// Refuses a source, debit receipt, poll cause, or frame mismatch before
    /// the original owner is published.
    pub fn publish_before_instruction_exit(
        &mut self,
        ordinal: u32,
        exit: NativeMixedScalarLoopExit,
        frame: &mut NativeMixedScalarLoopFrame,
    ) -> Result<NativeTermControlStep, NativeLocalCallEntryRefusal> {
        let site = *self
            .plan
            .term_control()
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let mixed = *self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if mixed.source != site.source
            || frame.source_ordinal != ordinal
            || frame.base_y_top != self.base_y_top
            || frame.base_stack_words != self.base_stack_words
            || frame.small_mask & !0x0f != 0
            || frame.small_mask & !initialized_small_mask(mixed.initialized_before) != 0
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (dispatcher_steps, preemptible) = self.context_dispatch_state()?;
        if frame.slot_steps < dispatcher_steps {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let yield_enabled = preemptible && P::ALLOW_PREEMPTION;
        if frame.yield_enabled != yield_enabled {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        if exit != NativeMixedScalarLoopExit::Deopt {
            let source_steps = frame.slot_steps.saturating_add(1);
            if !frame.paid_present {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            match exit {
                NativeMixedScalarLoopExit::Budget
                    if !yield_enabled
                        || !(P::YieldStrategy::should_yield(frame.fcalls)
                            || source_steps >= SLOT_STEP_CAP
                            || frame.young_pressure) =>
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                NativeMixedScalarLoopExit::Epoch
                    if !site.poll_before_operation =>
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                _ => {}
            }
        }
        if frame.paid_present {
            if frame.paid_debit != site.opcode_debit {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        } else if frame.paid_debit != 0 {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let state_result = self.inner.loan.with_term_lexical_context(
            &mut self.inner.lexical,
            |process,
             terms,
             _workspace,
             _read_used,
             _zero_charge_lexical_root_admissions,
             request,
             published,
             _lease,
             _identity_domain| {
            let state = process
                .native_local_call
                .active
                .as_ref()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            if *published
                || state.generation != request.generation
                || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                || state.observed != self.observed_epoch
                || !mixed_frame_matches(
                    process.y_top,
                    process.stack_words,
                    self.base_y_top,
                    self.base_stack_words,
                    mixed.frame_before,
                )
            {
                return Err(NativeLocalCallEntryRefusal::Stale);
            }
            materialize_small_shadows(process, terms, frame.small_mask, frame.small)?;
            process.ip = site.source.offset.index();
            process.fcalls = frame.fcalls;
            let state = process
                .native_local_call
                .active
                .as_mut()
                .expect("qualified original mixed-loop holder");
            state.source = site.source;
            state.resume = site.source.offset.index() as u64 + 1;
            state.paid = frame.paid_present.then_some(frame.paid_debit);
            Ok(())
        },
        )??;
        let _ = state_result;
        let published_steps = match exit {
            NativeMixedScalarLoopExit::Deopt => frame.slot_steps,
            NativeMixedScalarLoopExit::Budget | NativeMixedScalarLoopExit::Epoch => {
                frame.slot_steps.saturating_add(1)
            }
        };
        self.set_context_slot_steps(published_steps)?;

        let (result, step) = match exit {
            NativeMixedScalarLoopExit::Deopt => (
                NativeTermControlResult::BeforeInstructionDeopt,
                NativeTermControlStep::BeforeInstructionDeopt,
            ),
            NativeMixedScalarLoopExit::Budget => {
                let yielded = self.publish_dispatcher_budget_yield(
                    site.source.offset.index(),
                    frame.fcalls,
                    published_steps,
                );
                match yielded {
                    Ok(()) => (
                        NativeTermControlResult::BudgetBeforeInstruction,
                        NativeTermControlStep::Yield,
                    ),
                    Err(error) => (
                        NativeTermControlResult::Pending(error),
                        NativeTermControlStep::Pending,
                    ),
                }
            }
            NativeMixedScalarLoopExit::Epoch => (
                NativeTermControlResult::EpochBeforeInstruction,
                NativeTermControlStep::Interrupt,
            ),
        };
        self.inner.escape.output = Some(result);
        self.anchor = Some(ordinal);
        Ok(step)
    }

    /// Retain the exact framework panic from the generated callback boundary.
    pub fn retain_framework_panic(
        &mut self,
        payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        self.inner.retain_framework_panic(payload)
    }

    /// Transfer original operation output and caught panic after execution stops.
    #[must_use]
    pub fn take_output(&mut self) -> Option<NativeTermControlInvocationEscape> {
        self.inner.take_output()
    }

    fn context_dispatch_state(&mut self) -> Result<(u32, bool), NativeLocalCallEntryRefusal> {
        match &mut self.inner.loan.original {
            NativeTermControlOriginal::Context(context) => {
                Ok((context.slot_steps(), context.preemptible()))
            }
            NativeTermControlOriginal::Direct(_) => Err(NativeLocalCallEntryRefusal::Stale),
        }
    }

    fn set_context_slot_steps(
        &mut self,
        steps: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        match &mut self.inner.loan.original {
            NativeTermControlOriginal::Context(context) => {
                context.set_slot_steps(steps);
                Ok(())
            }
            NativeTermControlOriginal::Direct(_) => Err(NativeLocalCallEntryRefusal::Stale),
        }
    }

    fn publish_dispatcher_budget_yield(
        &mut self,
        ip: usize,
        fcalls: i32,
        steps: u32,
    ) -> Result<(), InterpError> {
        match &mut self.inner.loan.original {
            NativeTermControlOriginal::Context(context) => {
                context.publish_native_budget_yield(ip, fcalls, steps)
            }
            NativeTermControlOriginal::Direct(_) => unreachable!("mixed loop requires Dispatcher"),
        }
    }

    fn refresh_successor(
        &mut self,
        ordinal: u32,
        target: dreamvm_native_statepoint::MixedScalarFlowTarget,
        slot_steps: u32,
    ) -> Result<NativeMixedScalarLoopFrame, NativeLocalCallEntryRefusal> {
        let (dispatcher_steps, preemptible) = self.context_dispatch_state()?;
        if dispatcher_steps != slot_steps {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let mixed = *self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if mixed.frame_before != target.frame
            || mixed.initialized_before != target.initialized
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let (fcalls, small_mask, small) = self.inner.loan.with_term_context(|process, terms| {
            if process.ip != mixed.source.offset.index()
                || !mixed_frame_matches(
                    process.y_top,
                    process.stack_words,
                    self.base_y_top,
                    self.base_stack_words,
                    target.frame,
                )
            {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let mut small = [0; 4];
            let mask = project_small_shadows(process, terms, target.initialized, &mut small)?;
            Ok((process.fcalls, mask, small))
        })??;
        Ok(NativeMixedScalarLoopFrame {
            source_ordinal: ordinal,
            paid_debit: 0,
            paid_present: false,
            slot_steps,
            fcalls,
            young_pressure: dreamvm_gc::young_alloc_pressure(),
            yield_enabled: preemptible && P::ALLOW_PREEMPTION,
            base_y_top: self.base_y_top,
            base_stack_words: self.base_stack_words,
            small_mask,
            small,
        })
    }

    fn finish_site_result(
        &mut self,
        site: dreamvm_native_statepoint::TermControlSite,
        result: NativeTermControlResult,
    ) -> Result<NativeTermControlStep, NativeLocalCallEntryRefusal> {
        let step = match &result {
            NativeTermControlResult::Completed { next_ip } => {
                let dreamvm_native_statepoint::TermControlFlow::Operation {
                    success, failure, ..
                } = site.flow
                else {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                };
                let names = |ordinal: u32| {
                    self.plan
                        .term_control()
                        .sites()
                        .get(ordinal as usize)
                        .is_some_and(|next| next.source.offset.index() == *next_ip)
                };
                if let Some(ordinal) = success.filter(|ordinal| names(*ordinal)) {
                    NativeTermControlStep::Success { ordinal }
                } else if let Some(ordinal) = failure.filter(|ordinal| names(*ordinal)) {
                    NativeTermControlStep::BranchFailure { ordinal }
                } else {
                    self.inner.escape.output = Some(NativeTermControlResult::Pending(
                        InterpError::MalformedLexicalOperand,
                    ));
                    return Ok(NativeTermControlStep::Terminal);
                }
            }
            NativeTermControlResult::Pending(error) => {
                if matches!(
                    site.flow,
                    dreamvm_native_statepoint::TermControlFlow::Operation {
                        operation: dreamvm_native_statepoint::TermControlOperation::CallExt
                            | dreamvm_native_statepoint::TermControlOperation::Move
                            | dreamvm_native_statepoint::TermControlOperation::Allocate
                            | dreamvm_native_statepoint::TermControlOperation::Deallocate
                            | dreamvm_native_statepoint::TermControlOperation::IsInteger
                            | dreamvm_native_statepoint::TermControlOperation::IsGe
                            | dreamvm_native_statepoint::TermControlOperation::GcBif2
                            | dreamvm_native_statepoint::TermControlOperation::CallOnly,
                        ..
                    }
                ) || matches!(
                    error,
                    InterpError::MapUpdateSettlementRequested { .. }
                        | InterpError::GetMapElementsSettlementRequested { .. }
                        | InterpError::PutTupleConstructionRequested { .. }
                        | InterpError::TupleElementProjectionRequested { .. }
                        | InterpError::OperandMaterializationRequested { .. }
                        | InterpError::LexicalSemanticService { .. }
                        | InterpError::LexicalSemanticRootRequested { .. }
                        | InterpError::LexicalSemanticWorkspaceRequested { .. }
                ) {
                    NativeTermControlStep::Pending
                } else {
                    NativeTermControlStep::Terminal
                }
            }
            NativeTermControlResult::AfterEffectHandoff { .. } => {
                NativeTermControlStep::AfterEffectHandoff
            }
            NativeTermControlResult::BudgetBeforeInstruction => NativeTermControlStep::Yield,
            NativeTermControlResult::EpochBeforeInstruction => NativeTermControlStep::Interrupt,
            NativeTermControlResult::BeforeInstructionDeopt
            | NativeTermControlResult::HeapCheckPending => {
                NativeTermControlStep::BeforeInstructionDeopt
            }
            NativeTermControlResult::Return(_) => NativeTermControlStep::Return,
            NativeTermControlResult::RepeatOriginalOpcode => {
                NativeTermControlStep::RepeatOriginalOpcode
            }
        };
        if !matches!(&result, NativeTermControlResult::Completed { .. }) {
            self.inner.escape.output = Some(result);
        }
        Ok(step)
    }
}

fn initialized_small_mask(initialized: dreamvm_native_statepoint::InitializedIntegerWords) -> u32 {
    use dreamvm_ir::Register;
    let mut mask = 0;
    for (bit, register) in [Register::X(0), Register::X(1), Register::Y(0), Register::Y(1)]
        .into_iter()
        .enumerate()
    {
        if initialized.contains(register) {
            mask |= 1 << bit;
        }
    }
    mask
}

fn mixed_frame_matches(
    y_top: usize,
    stack_words: usize,
    base_y_top: u64,
    base_stack_words: u64,
    frame: dreamvm_ir::FrameState,
) -> bool {
    let (y_delta, stack_delta) = match frame {
        dreamvm_ir::FrameState::NoFrame => (0u64, 0u64),
        dreamvm_ir::FrameState::Open { slots } => {
            (u64::from(slots), u64::from(slots) + 1)
        }
    };
    u64::try_from(y_top).ok()
        == base_y_top.checked_add(y_delta)
        && u64::try_from(stack_words).ok()
            == base_stack_words.checked_add(stack_delta)
}

fn project_small_shadows(
    process: &ProcessImpl<impl SchedulingPolicy>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    initialized: dreamvm_native_statepoint::InitializedIntegerWords,
    small: &mut [i64; 4],
) -> Result<u32, NativeLocalCallEntryRefusal> {
    use dreamvm_ir::Register;
    let mut mask = 0;
    for (bit, register) in [Register::X(0), Register::X(1), Register::Y(0), Register::Y(1)]
        .into_iter()
        .enumerate()
    {
        if !initialized.contains(register) {
            continue;
        }
        let Ok(word) = process.resident_process_word(register) else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let value = terms
            .owner_lexical_small(word)
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
        if let Some(value) = value {
            small[bit] = value;
            mask |= 1 << bit;
        }
    }
    Ok(mask)
}

fn materialize_small_shadows(
    process: &mut ProcessImpl<impl SchedulingPolicy>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    mask: u32,
    small: [i64; 4],
) -> Result<(), NativeLocalCallEntryRefusal> {
    use dreamvm_ir::Register;
    if mask & !0x0f != 0 {
        return Err(NativeLocalCallEntryRefusal::Publication);
    }
    for (bit, register) in [Register::X(0), Register::X(1), Register::Y(0), Register::Y(1)]
        .into_iter()
        .enumerate()
    {
        if mask & (1 << bit) == 0 {
            continue;
        }
        let word = terms
            .small_word(small[bit])
            .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
        process
            .write_process_word(register, word)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
    }
    Ok(())
}
