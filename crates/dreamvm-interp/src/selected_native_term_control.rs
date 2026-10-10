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
    pub fn consume_site(
        &mut self,
        ordinal: u32,
        opcode_debit: u32,
        poll_before_operation: bool,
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
        if self.original.process.fcalls <= 0 {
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
        let result = self.original.consume_term_control_site(
            &site,
            workspace,
            lease,
            identity_domain,
            resolve_atom,
        )?;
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
        if matches!(result, NativeTermControlResult::RepeatOriginalOpcode) {
            self.original
                .process
                .native_local_call
                .active
                .as_mut()
                .expect("original holder survives partial map completion")
                .paid = None;
        }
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
