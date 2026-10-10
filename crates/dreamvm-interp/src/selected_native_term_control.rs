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
        &mut self,
        site: &dreamvm_native_statepoint::TermControlSite,
        workspace: &PreparedLexicalSemanticWorkspace,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::TermBuildAtomResolver,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::{TermControlFlow, TermControlOperation as Operation};
        let TermControlFlow::Operation { operation, .. } = site.flow else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.published
            || state.generation != self.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.request.owner.0)
            || site.source.function != state.source.function
            || site.source.offset.index() != self.process.ip
            || !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !self
                .request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
            || !lease.belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let owner = self.request.owner.shared_dispatch_borrow();
        let instruction = owner
            .module()
            .instructions
            .get(self.process.ip)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        // Validate the complete primitive family before any source or destination
        // mutation. The plan names operations, never supplies alternate operands.
        if !matches!(
            (operation, instruction),
            (Operation::Move, Instruction::Move { .. })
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
            return self
                .prepare_paid_term_return()
                .map(NativeTermControlResult::Return);
        }
        if let Instruction::TestHeap { heap_need, live } = instruction {
            self.process.record_gc_live(*live);
            if !dreamvm_gc::request_young_capacity(*heap_need as usize) {
                return Ok(NativeTermControlResult::HeapCheckPending);
            }
            self.process.ip += 1;
            return Ok(NativeTermControlResult::Completed {
                next_ip: self.process.ip,
            });
        }
        let terms = dreamvm_process::ProcessTermContext::new(self.scope);
        let result: Result<(), InterpError> = (|| {
            match instruction {
                Instruction::Move { src, dst } => {
                    let prepared = self.process.prepare_operand(
                        src,
                        *dst,
                        owner.shared_dispatch_borrow(),
                        self.process.ip,
                    )?;
                    self.process.publish_prepared_operand(prepared, *dst)?;
                    self.process.ip += 1;
                }
                Instruction::IsMap { fail, src } => {
                    let passed = with_lexical_operand(
                        src,
                        self.process,
                        owner.activated_module(),
                        &terms,
                        |term| {
                            term.class()
                                .map(|class| matches!(class, LexicalTermClass::Map { .. }))
                                .map_err(|_| InterpError::MalformedLexicalOperand)
                        },
                    )?;
                    self.process.ip = if passed {
                        self.process.ip + 1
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
                        self.process,
                        owner.activated_module(),
                        &terms,
                        |term| {
                            match instruction {
                            Instruction::IsTaggedTuple { arity, tag, .. } => term.is_tagged_tuple(*arity as usize, owner.atom(*tag)),
                            Instruction::TestArity { arity, .. } => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { arity: actual } if actual == *arity as usize)),
                            _ => term.class().map(|class| matches!(class, LexicalTermClass::Tuple { .. })),
                        }.map_err(|_| InterpError::MalformedLexicalOperand)
                        },
                    )?;
                    self.process.ip = if passed {
                        self.process.ip + 1
                    } else {
                        if *fail == Label::NO_FAIL {
                            return Err(InterpError::GuardFailedNoBranch);
                        }
                        resolve_label(owner.module(), *fail)?
                    };
                }
                Instruction::GetTupleElement { src, index, dst } => {
                    self.process.selected_tuple_element_projection(
                        &terms,
                        owner.shared_dispatch_borrow(),
                        src,
                        *index as usize,
                        *dst,
                    )?;
                }
                Instruction::GetMapElements { fail, src, pairs } => {
                    match self
                        .process
                        .selected_get_map_elements(*fail, src, pairs, &owner)
                    {
                        Err(InterpError::GetMapElementsSettlementRequested { request }) => {
                            match self
                                .process
                                .try_settle_lexical_get_map_elements(request, &terms, lease)
                            {
                                Ok(result) => result.map_err(InterpError::from)?,
                                Err(request) => {
                                    return Err(InterpError::GetMapElementsSettlementRequested {
                                        request,
                                    });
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
                    match self.process.admit_selected_map_update(
                        operation, *fail, *live, src, *dst, pairs, false, &owner,
                    ) {
                        Err(InterpError::MapUpdateSettlementRequested { request }) => match self
                            .process
                            .try_settle_lexical_map_update(request, &terms, lease)
                        {
                            Ok(result) => result.map_err(InterpError::from)?,
                            Err(request) => {
                                return Err(InterpError::MapUpdateSettlementRequested { request });
                            }
                        },
                        Err(error) => return Err(error),
                        Ok(_) => return Err(MapUpdateSettlementFailure::StaleRequest.into()),
                    }
                }
                Instruction::PutTuple { dst, elements } => {
                    if self.process.resident_stateless_bif.is_some() {
                        return Err(ResidentStatelessBifFailure::StaleRequest.into());
                    }
                    let request = ResidentPutTupleRequest {
                        generation: self
                            .process
                            .next_resident_stateless_bif_generation
                            .ok_or(ResidentStatelessBifFailure::GenerationExhausted)?,
                        resume_ip: self.process.ip,
                        destination: *dst,
                        arity: elements.len(),
                    };
                    if !self.process.try_running_put_tuple(
                        owner.activated_module(),
                        &request,
                        &terms,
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
        Ok(match result {
            Ok(())
                if self.process.ip == site.source.offset.index()
                    && matches!(operation, Operation::MapLookup | Operation::MapUpdate) =>
            {
                NativeTermControlResult::RepeatOriginalOpcode
            }
            Ok(()) => NativeTermControlResult::Completed {
                next_ip: self.process.ip,
            },
            Err(error) => NativeTermControlResult::Pending(error),
        })
    }
}

/// One sealed term plan borrowed beside its original execution owner.
/// No term values or independent execution state are retained here.
#[doc(hidden)]
pub struct NativeTermControlLoan<'scope, 'loan, 'heap, 'plan, P: SchedulingPolicy> {
    original: &'scope mut NativeLocalCallLoan<'loan, 'heap, P>,
    plan: &'plan dreamvm_native_statepoint::TermControlPlan,
    binding: dreamvm_ir::CompilerExecutionBinding<'loan, 'plan>,
}

impl<'loan, 'heap, P: SchedulingPolicy> NativeLocalCallLoan<'loan, 'heap, P> {
    /// Bind the exact sealed term plan to this original admitted callable.
    ///
    /// # Errors
    /// Refuses a different function or module before any operation effects.
    pub fn with_term_control_plan<'plan, R>(
        &mut self,
        plan: &'plan dreamvm_native_statepoint::TermControlPlan,
        callback: impl FnOnce(NativeTermControlLoan<'_, 'loan, 'heap, 'plan, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let request = self.request;
        let binding = plan
            .execution()
            .bind(request.owner.module())
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || state.source.function != plan.execution().source
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(callback(NativeTermControlLoan {
            original: self,
            plan,
            binding,
        }))
    }
}

impl<P: SchedulingPolicy> NativeTermControlLoan<'_, '_, '_, '_, P> {
    /// Qualify a helper's exact sealed site and phase before effects.
    ///
    /// The debit and poll arguments are observations of the emitted packet,
    /// never permission to execute or change the original reduction budget.
    ///
    /// # Errors
    /// Refuses mismatched constants, source, cost or current holder identity.
    pub fn qualify_site(
        &self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
    ) -> Result<&dreamvm_native_statepoint::TermControlSite, NativeLocalCallEntryRefusal> {
        let site = self
            .plan
            .sites()
            .get(ordinal as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let instruction = self
            .binding
            .resolve_instruction(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let state = self
            .original
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if site.opcode_debit != opcode_debit
            || site.poll_before_operation != poll_before_operation
            || opcode_debit != P::CostModel::cost(instruction)
            || site.source.offset.index() != self.original.process.ip
            || site.source.function != state.source.function
            || state.generation != self.original.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.original.request.owner.0)
            || self.original.published
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(site)
    }
}

impl<P: SchedulingPolicy> NativeTermControlLoan<'_, '_, '_, '_, P> {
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
    fn consume_site(
        &mut self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
        steps: u32,
        workspace: &PreparedLexicalSemanticWorkspace,
        lease: &SchedulerTermLease,
        identity_domain: &dreamvm_term::VmIdentityDomain,
        resolve_atom: impl dreamvm_term::TermBuildAtomResolver,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        let site = *self.qualify_site(ordinal, opcode_debit, poll_before_operation)?;
        if !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !lease.belongs_to_vm(identity_domain)
            || !self
                .original
                .request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let debit =
            i32::try_from(opcode_debit).map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let state = self
            .original
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let already_paid = match state.paid {
            None => false,
            Some(paid) if state.source == site.source && paid == opcode_debit => true,
            Some(_) => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        if !already_paid {
            self.original.process.fcalls = self.original.process.fcalls.saturating_sub(debit);
        }
        let state = self
            .original
            .process
            .native_local_call
            .active
            .as_mut()
            .expect("qualified original native holder");
        state.source = site.source;
        state.resume = site.source.offset.index() as u64 + 1;
        state.paid = Some(opcode_debit);
        if P::ALLOW_PREEMPTION
            && (P::YieldStrategy::should_yield(self.original.process.fcalls)
                || steps >= SLOT_STEP_CAP
                || dreamvm_gc::young_alloc_pressure())
        {
            return Ok(NativeTermControlResult::BudgetBeforeInstruction);
        }
        if poll_before_operation
            && self
                .original
                .code_epoch()
                .load(std::sync::atomic::Ordering::Acquire)
                != self
                    .original
                    .process
                    .native_local_call
                    .active
                    .as_ref()
                    .expect("qualified original native holder")
                    .observed
        {
            return Ok(NativeTermControlResult::EpochBeforeInstruction);
        }
        let result = match self.original.consume_term_control_site(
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
                self.plan
                    .sites()
                    .get(ordinal as usize)
                    .is_some_and(|next| next.source.offset.index() == next_ip)
            }) {
                // Effects already belong to the original process. Report the
                // original terminal error; never offer before-instruction replay.
                return Ok(NativeTermControlResult::Pending(
                    InterpError::MalformedLexicalOperand,
                ));
            }
            self.original
                .process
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
    /// Transfer the paid original Return to its ordinary scheduler consumer.
    ///
    /// # Errors
    /// Refuses a stale or unpaid Return before transferring control.
    fn prepare_paid_term_return(
        &mut self,
    ) -> Result<NativeTermReturnRequest, NativeLocalCallEntryRefusal> {
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if self.published
            || state.generation != self.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.request.owner.0)
            || state.source.offset.index() != self.process.ip
            || !matches!(
                self.request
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
            owner: self.request.owner.shared_dispatch_borrow(),
            generation: state.generation,
            source: state.source,
        };
        self.published = true;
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
}

/// Actual invocation services borrowed beside the sole original term lender.
/// The one-shot output carries only original control custody until Task takes it.
#[doc(hidden)]
pub struct NativeTermControlInvocationScope<
    'services,
    'scope,
    'loan,
    'heap,
    'plan,
    P: SchedulingPolicy,
> {
    loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'plan, P>,
    workspace: &'services PreparedLexicalSemanticWorkspace,
    lease: &'services SchedulerTermLease,
    identity_domain: &'services dreamvm_term::VmIdentityDomain,
    atoms: &'services dreamvm_atom_table::AtomTable,
    output: Option<NativeTermControlResult>,
    steps: u32,
}
impl<'services, 'scope, 'loan, 'heap, 'plan, P: SchedulingPolicy>
    NativeTermControlInvocationScope<'services, 'scope, 'loan, 'heap, 'plan, P>
{
    /// Borrow the original call services for one generated invocation.
    ///
    /// # Errors
    /// Refuses a workspace barrier or foreign VM before any effects.
    pub fn new(
        loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'plan, P>,
        workspace: &'services PreparedLexicalSemanticWorkspace,
        lease: &'services SchedulerTermLease,
        identity_domain: &'services dreamvm_term::VmIdentityDomain,
        atoms: &'services dreamvm_atom_table::AtomTable,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        if !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !lease.belongs_to_vm(identity_domain)
            || !loan
                .original
                .request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(Self {
            loan,
            workspace,
            lease,
            identity_domain,
            atoms,
            output: None,
            steps: 0,
        })
    }

    fn stop_at_direct_source(&mut self, source: InstructionSource) {
        let state = self
            .loan
            .original
            .process
            .native_local_call
            .active
            .as_mut()
            .expect("bound original native holder");
        state.source = source;
        state.resume = source.offset.index() as u64 + 1;
        state.paid = Some(0);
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
        while self.loan.original.process.ip != requested_source.offset.index() {
            let source_ip = self.loan.original.process.ip;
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
            self.stop_at_direct_source(source);
            if P::ALLOW_PREEMPTION
                && (P::YieldStrategy::should_yield(self.loan.original.process.fcalls)
                    || self.steps >= SLOT_STEP_CAP
                    || dreamvm_gc::young_alloc_pressure())
            {
                return Ok(Some(NativeTermControlResult::BudgetBeforeInstruction));
            }
            if self
                .loan
                .original
                .code_epoch()
                .load(std::sync::atomic::Ordering::Acquire)
                != self
                    .loan
                    .original
                    .process
                    .native_local_call
                    .active
                    .as_ref()
                    .expect("bound original native holder")
                    .observed
            {
                return Ok(Some(NativeTermControlResult::EpochBeforeInstruction));
            }
            if matches!(
                instruction,
                Instruction::DebugLine { .. } | Instruction::FuncInfo { .. }
            ) {
                return Ok(Some(NativeTermControlResult::BeforeInstructionDeopt));
            }
            if matches!(instruction, Instruction::Label { .. })
                && (self.loan.original.process.debugger_entry_pending()
                    || self
                        .loan
                        .original
                        .process
                        .resident_stateless_bif
                        .as_ref()
                        .is_some_and(|holder| {
                            holder.resume_ip == source_ip
                                && (holder.site == ResidentStatelessBifSite::NifStartBifIntercept
                                    || holder.target == ResidentBifTarget::RuntimeDebuggerNotify)
                        }))
            {
                return Ok(Some(NativeTermControlResult::BeforeInstructionDeopt));
            }
            self.loan.original.process.ip = next_ip;
            self.loan
                .original
                .process
                .native_local_call
                .active
                .as_mut()
                .expect("bound original native holder")
                .paid = None;
        }
        Ok(None)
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
        if self.output.is_some() || self.loan.original.published {
            return Err(NativeLocalCallEntryRefusal::Stale);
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
            )
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let result = if let Some(stop) = self.advance_original_direct_sources(ordinal)? {
            stop
        } else {
            self.steps = self.steps.saturating_add(1);
            self.loan.consume_site(
                ordinal,
                opcode_debit,
                poll_before_operation,
                self.steps,
                self.workspace,
                self.lease,
                self.identity_domain,
                |atom: erly_symbols::Atom| self.atoms.intern(atom.as_str()),
            )?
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
                    error,
                    InterpError::MapUpdateSettlementRequested { .. }
                        | InterpError::GetMapElementsSettlementRequested { .. }
                        | InterpError::PutTupleConstructionRequested { .. }
                        | InterpError::TupleElementProjectionRequested { .. }
                        | InterpError::OperandMaterializationRequested { .. }
                ) {
                    NativeTermControlStep::Pending
                } else {
                    NativeTermControlStep::Terminal
                }
            }
            NativeTermControlResult::Return(_) => NativeTermControlStep::Return,
            NativeTermControlResult::BudgetBeforeInstruction => NativeTermControlStep::Yield,
            NativeTermControlResult::EpochBeforeInstruction => NativeTermControlStep::Interrupt,
            NativeTermControlResult::HeapCheckPending
            | NativeTermControlResult::BeforeInstructionDeopt => {
                NativeTermControlStep::BeforeInstructionDeopt
            }
        };
        self.output = Some(result);
        Ok(step)
    }

    /// Transfer the original one-shot output after generated execution stops.
    #[must_use]
    pub fn take_output(&mut self) -> Option<NativeTermControlResult> {
        let output = self.output.take();
        if output.is_some() {
            self.loan.original.published = true;
        }
        output
    }
}
