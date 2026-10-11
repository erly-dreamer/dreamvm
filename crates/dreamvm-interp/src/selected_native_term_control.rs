//! Original tuple and map consumers under the selected native heap loan.
use super::*;

/// Runtime binding for the selected BIF row used by a counter-loop artifact.
///
/// The dense handle is runtime-local. Artifacts retain only its value as one
/// component of the ABI 3.1 commitment; the invocation scope resolves the
/// source `CallExt` handle again and verifies it against the same loaded table.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCounterLoopBifBinding {
    bif_index: u32,
    table_abi: dreamvm_bif_erlang::BifAbiFingerprint,
    row_commitment: [u8; 32],
}

impl NativeCounterLoopBifBinding {
    /// Derive the bounded selected-row commitment used by an ABI 3.1 artifact.
    ///
    /// Returns `None` unless the dense row is the exact loaded DREAM
    /// `counters:add/3` callback with the selected explicit constant-cost
    /// contract. The callback address is checked here but is not serialized.
    #[must_use]
    pub fn from_table(
        table: &dreamvm_bif_erlang::BifTable,
        bif: dreamvm_term::BifRef,
    ) -> Option<Self> {
        use dreamvm_bif_traits::{
            BifCostModel, BifSchedule, BifVisibility, DeclaredBifCostKind,
            DeclaredBifCostProvenance, NativeAuthoringSurface, ReductionChargeOwner,
            ResolvedBifCostProvenance,
        };

        let entry = table.entry_view(bif)?;
        if entry.module != "counters"
            || entry.function != "add"
            || entry.arity != 3
            || entry.cost_model.constant() != Some(1)
            || entry.cost_metadata.declared_provenance != DeclaredBifCostProvenance::Explicit
            || entry.cost_metadata.charge_owner != ReductionChargeOwner::DispatchDescriptor
            || entry.cost_metadata.schedule != BifSchedule::Normal
            || entry.cost_metadata.authoring_surface != NativeAuthoringSurface::DreamBif
            || entry.cost_metadata.declared_cost_kind != DeclaredBifCostKind::Literal
            || entry.cost_metadata.declared_cost != Some("1")
            || entry.resolved_cost_provenance != ResolvedBifCostProvenance::SourceExplicit
            || entry.visibility != BifVisibility::Public
            || entry.capability.is_some()
            || entry.native_impl != "dreamvm-bif-erlang"
            || entry.origin != "dreamvm_bif_erlang::counters"
            || !matches!(entry.cost_model, BifCostModel::Constant(1))
            || !table.is_selected_counters_add(bif)
        {
            return None;
        }

        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"DREAM.abi31.counter-loop-bif-row.v1\0");
        digest.update(bif.index().to_le_bytes());
        fn string(digest: &mut Sha256, value: &str) {
            digest.update(u32::try_from(value.len()).unwrap_or(u32::MAX).to_le_bytes());
            digest.update(value.as_bytes());
        }
        string(&mut digest, entry.module);
        string(&mut digest, entry.function);
        digest.update(entry.arity.to_le_bytes());
        string(&mut digest, entry.native_impl);
        string(&mut digest, entry.origin);
        digest.update([0]); // Constant cost model.
        digest.update(1u32.to_le_bytes());
        digest.update([0]); // Explicit declaration.
        digest.update([0]); // Dispatch descriptor owns the fixed charge.
        digest.update([0]); // Normal scheduler class.
        digest.update([0]); // Canonical DREAM BIF authoring surface.
        digest.update([1]); // Literal source spelling.
        string(&mut digest, entry.cost_metadata.declared_cost?);
        digest.update([0]); // Source explicit cost provenance.
        let row_commitment = digest.finalize().into();
        let table_abi = table.abi_fingerprint().ok()?;
        Some(Self {
            bif_index: bif.index(),
            table_abi,
            row_commitment,
        })
    }

    /// Runtime-local dense index for the selected CallExt row.
    #[must_use]
    pub const fn bif_index(self) -> u32 {
        self.bif_index
    }

    /// Full loaded-table ABI identity committed by the artifact.
    #[must_use]
    pub const fn table_abi(self) -> dreamvm_bif_erlang::BifAbiFingerprint {
        self.table_abi
    }

    /// Selected constant-cost row identity committed by the artifact.
    #[must_use]
    pub const fn row_commitment(self) -> [u8; 32] {
        self.row_commitment
    }
}

/// One source-qualified status returned by the counter-loop lender.
///
/// The numeric values are part of the private ABI 3.1 bridge contract.
#[doc(hidden)]
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCounterLoopStep {
    /// The original frame is staged at the selected CallExt or next iteration.
    Continue = 0,
    /// The original source must be resumed or settled by its owner.
    Stop = 1,
    /// A source, paid phase, workspace, or frame invariant failed.
    Invalid = 2,
}

/// Exact original continuation held after the generated entry stops.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "once-only interpreter outcomes retain their original move-only custody"
)]
pub enum NativeCounterLoopOutcome {
    /// The exact current boundary has not started. Earlier region effects,
    /// if any, remain committed at the retained source and paid phase.
    BeforeEffect,
    /// Reduction, step, or allocation pressure stopped before an operation.
    YieldBeforeEffect,
    /// The code epoch changed before an operation.
    InterruptBeforeEffect,
    /// Reduction or pressure stopped after the selected BIF returned.
    YieldAfterEffect,
    /// The code epoch changed after the selected BIF returned.
    InterruptAfterEffect,
    /// One canonical request, exception, or terminal settlement is ready.
    Pending(InterpError),
    /// The original zero-clause Return belongs to the canonical return path.
    Return(NativeTermReturnRequest),
}

/// One-shot output and panic escrow for the generated counter entry.
#[doc(hidden)]
#[derive(Default)]
pub struct NativeCounterLoopInvocationEscape {
    output: Option<NativeCounterLoopOutcome>,
    panic: Option<Box<dyn core::any::Any + Send>>,
}

impl NativeCounterLoopInvocationEscape {
    /// Transfer both one-shot sources to the original scheduler owner.
    pub fn into_parts(
        self,
    ) -> (
        Option<NativeCounterLoopOutcome>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        (self.output, self.panic)
    }
}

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
        &mut self,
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
        let mut unrepresented_guard_failure = false;
        let result: Result<(), InterpError> = (|| {
            match instruction {
                Instruction::Swap { a, b } => {
                    self.process.swap_resident_register_words(*a, *b)?;
                    self.process.ip += 1;
                }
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
                    if !passed && failure.is_none() {
                        unrepresented_guard_failure = true;
                        return Ok(());
                    }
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
                    if !passed && failure.is_none() {
                        unrepresented_guard_failure = true;
                        return Ok(());
                    }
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
            Ok(()) if unrepresented_guard_failure => {
                NativeTermControlResult::BeforeInstructionDeopt
            }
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

    /// Bind one closed counter-loop source plan to its loaded BIF row and
    /// this original local-call owner.
    ///
    /// The runtime BifRef is recovered from the source CallExt and remains in
    /// the temporary loan. The persistent plan retains only the ABI 3.1 row
    /// commitment supplied by the producer.
    ///
    /// # Errors
    /// Refuses a changed source, callable generation, loaded table, or BIF row
    /// before any counter operation can run.
    pub fn with_counter_loop_plan<'plan, 'table, R>(
        &mut self,
        plan: &'plan dreamvm_native_statepoint::CounterLoopPlan,
        table: &'table dreamvm_bif_erlang::BifTable,
        expected: NativeCounterLoopBifBinding,
        callback: impl FnOnce(NativeCounterLoopLoan<'_, 'loan, 'heap, 'plan, 'table, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::CounterLoopSiteRole;

        let request = self.request;
        let binding = match plan.execution().bind(request.owner.module()) {
            Ok(binding) => binding,
            Err(_) => {
                #[cfg(feature = "scoped-term-control-jit")]
                eprintln!("counter-loop diagnostic: plan source bind rejected");
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        };
        let state = self
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let call_source = plan.site(CounterLoopSiteRole::CounterCall);
        let Some(instruction) = binding.resolve_instruction(call_source) else {
            #[cfg(feature = "scoped-term-control-jit")]
            eprintln!("counter-loop diagnostic: selected CallExt source unresolved");
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let Instruction::CallExt { arity: 3, dest } = instruction else {
            #[cfg(feature = "scoped-term-control-jit")]
            eprintln!("counter-loop diagnostic: selected source is not CallExt/3");
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let Some(bif) = dest.bif_ref() else {
            #[cfg(feature = "scoped-term-control-jit")]
            eprintln!("counter-loop diagnostic: selected CallExt has no BifRef");
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if expected.bif_index != bif.index()
            || expected.table_abi
                != table.abi_fingerprint().map_err(|_| {
                    #[cfg(feature = "scoped-term-control-jit")]
                    eprintln!("counter-loop diagnostic: loaded table fingerprint failed");
                    NativeLocalCallEntryRefusal::Publication
                })?
            || NativeCounterLoopBifBinding::from_table(table, bif) != Some(expected)
            || state.generation != request.generation
            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
            || state.source.function != plan.execution().source
            || call_source.function != state.source.function
            || self.published
        {
            #[cfg(feature = "scoped-term-control-jit")]
            {
                let table_matches = table.abi_fingerprint().ok() == Some(expected.table_abi);
                let row_matches =
                    NativeCounterLoopBifBinding::from_table(table, bif) == Some(expected);
                eprintln!(
                    "counter-loop diagnostic: final plan join rejected: index={} table={} row={} generation={} owner={} function={} call_source={} published={}",
                    expected.bif_index == bif.index(),
                    table_matches,
                    row_matches,
                    state.generation == request.generation,
                    Arc::ptr_eq(&state.owner.0, &request.owner.0),
                    state.source.function == plan.execution().source,
                    call_source.function == state.source.function,
                    self.published,
                );
            }
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(callback(NativeCounterLoopLoan {
            original: self,
            plan,
            binding,
            bif,
            bif_binding: expected,
            table,
        }))
    }
}

/// One sealed counter-loop plan under its original process and heap lender.
///
/// It retains no term word, root pointer, or second execution owner.
#[doc(hidden)]
pub struct NativeCounterLoopLoan<'scope, 'loan, 'heap, 'plan, 'table, P: SchedulingPolicy> {
    original: &'scope mut NativeLocalCallLoan<'loan, 'heap, P>,
    plan: &'plan dreamvm_native_statepoint::CounterLoopPlan,
    binding: dreamvm_ir::CompilerExecutionBinding<'loan, 'plan>,
    bif: dreamvm_term::BifRef,
    bif_binding: NativeCounterLoopBifBinding,
    table: &'table dreamvm_bif_erlang::BifTable,
}

impl<P: SchedulingPolicy> NativeCounterLoopLoan<'_, '_, '_, '_, '_, P> {
    /// Check that a code packet names this exact source plan and loaded BIF row.
    #[must_use]
    pub fn matches_plan(
        &self,
        plan: &dreamvm_native_statepoint::CounterLoopPlan,
        bif: NativeCounterLoopBifBinding,
    ) -> bool {
        core::ptr::eq(self.plan, plan) && self.bif_binding == bif
    }

    /// Runtime-local selected BifRef, retained only for this invocation.
    #[must_use]
    pub const fn bif(&self) -> dreamvm_term::BifRef {
        self.bif
    }

    /// Stable row commitment joined to the loaded table for this invocation.
    #[must_use]
    pub const fn bif_binding(&self) -> NativeCounterLoopBifBinding {
        self.bif_binding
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
            || (if matches!(
                site.flow,
                dreamvm_native_statepoint::TermControlFlow::BeforeInstructionEscape
            ) {
                opcode_debit != 0 || !matches!(instruction, Instruction::CallOnly { .. })
            } else {
                opcode_debit != P::CostModel::cost(instruction)
            })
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

/// Actual invocation services borrowed beside the original counter-loop loan.
///
/// A generated body owns the control-flow backedge. This scope performs the
/// source-fixed frame and selected BIF operations while retaining all X/Y
/// roots in the process's existing banks.
#[doc(hidden)]
pub struct NativeCounterLoopInvocationScope<
    'services,
    'scope,
    'loan,
    'heap,
    'plan,
    'table,
    P: SchedulingPolicy,
> {
    loan: &'services mut NativeCounterLoopLoan<'scope, 'loan, 'heap, 'plan, 'table, P>,
    workspace: &'services mut PreparedLexicalSemanticWorkspace,
    read_used_this_lease: &'services mut bool,
    lease: &'services SchedulerTermLease,
    identity_domain: &'services dreamvm_term::VmIdentityDomain,
    ok_atom_index: dreamvm_term::AtomIndex,
    // Keep the original VM registry available to the source-bound CallExt
    // and self-tail-call admission gates.
    _vm_registries: &'services dreamvm_bif_erlang::vm_registries::VmRegistries,
    escape: NativeCounterLoopInvocationEscape,
    steps: u32,
    epoch: &'services std::sync::atomic::AtomicU64,
    effect_committed: bool,
}

impl<'services, 'scope, 'loan, 'heap, 'plan, 'table, P: SchedulingPolicy>
    NativeCounterLoopInvocationScope<'services, 'scope, 'loan, 'heap, 'plan, 'table, P>
{
    /// Borrow the original scheduler and term services for one generated entry.
    ///
    /// # Errors
    /// Refuses workspace barriers, a foreign VM, or a different code epoch
    /// before effects.
    pub fn new(
        loan: &'services mut NativeCounterLoopLoan<'scope, 'loan, 'heap, 'plan, 'table, P>,
        workspace: &'services mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'services mut bool,
        lease: &'services SchedulerTermLease,
        identity_domain: &'services dreamvm_term::VmIdentityDomain,
        atoms: &'services dreamvm_atom_table::AtomTable,
        vm_registries: &'services dreamvm_bif_erlang::vm_registries::VmRegistries,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        if !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !lease.belongs_to_vm(identity_domain)
            || !core::ptr::eq(epoch, loan.original.code_epoch())
            || !loan
                .original
                .request
                .owner
                .activated_module()
                .belongs_to_vm(identity_domain)
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let ok_atom_index = loan
            .table
            .selected_nonreplayable_fixed_return_atom(loan.bif)
            .filter(|atom| atom.as_str() == "ok")
            .and_then(|atom| atoms.intern(atom.as_str()).ok())
            .ok_or_else(|| {
                #[cfg(feature = "scoped-term-control-jit")]
                eprintln!("counter-loop diagnostic: selected fixed ok atom unavailable");
                NativeLocalCallEntryRefusal::Publication
            })?;
        Ok(Self {
            loan,
            workspace,
            read_used_this_lease,
            lease,
            identity_domain,
            ok_atom_index,
            _vm_registries: vm_registries,
            escape: NativeCounterLoopInvocationEscape::default(),
            steps: 0,
            epoch,
            effect_committed: false,
        })
    }

    /// Borrow the original service epoch independently of invocation control.
    #[must_use]
    pub fn code_epoch(&self) -> &'services std::sync::atomic::AtomicU64 {
        self.epoch
    }

    /// Check a code packet against the exact plan and selected loaded row.
    #[must_use]
    pub fn matches_plan(
        &self,
        plan: &dreamvm_native_statepoint::CounterLoopPlan,
        bif: NativeCounterLoopBifBinding,
    ) -> bool {
        self.loan.matches_plan(plan, bif)
    }

    /// Capture a panic crossing the private generated entry boundary.
    pub fn capture_panic(&mut self, panic: Box<dyn core::any::Any + Send>) {
        if self.escape.panic.is_none() {
            self.escape.panic = Some(panic);
        }
    }

    /// Take the one-shot original outcome after the generated body returns.
    pub fn take_output(&mut self) -> Option<NativeCounterLoopOutcome> {
        self.escape.output.take()
    }

    /// Transfer outcome and panic custody after all generated borrows end.
    pub fn into_parts(
        self,
    ) -> (
        Option<NativeCounterLoopOutcome>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        self.escape.into_parts()
    }

    fn counter_source(
        &self,
        offset: usize,
    ) -> Result<dreamvm_ir::InstructionSource, NativeLocalCallEntryRefusal> {
        let source = dreamvm_ir::InstructionSource {
            function: self.loan.plan.execution().source,
            offset: dreamvm_ir::InstructionOffset::new(offset),
        };
        self.loan
            .binding
            .resolve_instruction(source)
            .map(|_| source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)
    }

    fn mark_counter_position(
        &mut self,
        source: dreamvm_ir::InstructionSource,
        paid: Option<u32>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let index = source.offset.index();
        self.loan
            .binding
            .resolve_instruction(source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let state = self
            .loan
            .original
            .process
            .native_local_call
            .active
            .as_mut()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if state.generation != self.loan.original.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.loan.original.request.owner.0)
            || state.source.function != source.function
            || self.loan.original.published
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.loan.original.process.ip = index;
        state.source = source;
        state.resume = index as u64 + 1;
        state.paid = paid;
        Ok(())
    }

    fn stop_counter_boundary(
        &mut self,
        outcome: NativeCounterLoopOutcome,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        if self.escape.output.is_some() {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        self.escape.output = Some(outcome);
        Ok(NativeCounterLoopStep::Stop)
    }

    fn counter_boundary_outcome(&self, interrupted: bool) -> NativeCounterLoopOutcome {
        match (self.effect_committed, interrupted) {
            (false, false) => NativeCounterLoopOutcome::YieldBeforeEffect,
            (false, true) => NativeCounterLoopOutcome::InterruptBeforeEffect,
            (true, false) => NativeCounterLoopOutcome::YieldAfterEffect,
            (true, true) => NativeCounterLoopOutcome::InterruptAfterEffect,
        }
    }

    fn enter_counter_source(
        &mut self,
        source: dreamvm_ir::InstructionSource,
        instruction: &Instruction,
    ) -> Result<Option<NativeCounterLoopOutcome>, NativeLocalCallEntryRefusal> {
        use std::sync::atomic::Ordering;

        let debit = P::CostModel::cost(instruction);
        let debit_i32 =
            i32::try_from(debit).map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let process = &mut *self.loan.original.process;
        let state = process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        if state.generation != self.loan.original.request.generation
            || !Arc::ptr_eq(&state.owner.0, &self.loan.original.request.owner.0)
            || state.source.function != source.function
            || source.function != self.loan.plan.execution().source
            || self.loan.original.published
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let already_paid = match state.paid {
            None => false,
            Some(paid) if state.source == source && paid == debit => true,
            Some(_) => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        process.ip = source.offset.index();
        if !already_paid {
            process.fcalls = process.fcalls.saturating_sub(debit_i32);
        }
        let state = process
            .native_local_call
            .active
            .as_mut()
            .expect("qualified original native holder");
        state.source = source;
        state.resume = source.offset.index() as u64 + 1;
        state.paid = Some(debit);
        self.steps = self.steps.saturating_add(1);
        if P::ALLOW_PREEMPTION
            && (P::YieldStrategy::should_yield(process.fcalls)
                || self.steps >= SLOT_STEP_CAP
                || dreamvm_gc::young_alloc_pressure())
        {
            return Ok(Some(self.counter_boundary_outcome(false)));
        }
        if self.epoch.load(Ordering::Acquire) != state.observed {
            return Ok(Some(self.counter_boundary_outcome(true)));
        }
        Ok(None)
    }

    fn advance_counter_markers_to(
        &mut self,
        target: dreamvm_ir::InstructionSource,
    ) -> Result<Option<NativeCounterLoopStep>, NativeLocalCallEntryRefusal> {
        loop {
            let current = self.loan.original.process.ip;
            if current == target.offset.index() {
                return Ok(None);
            }
            if current > target.offset.index() {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            let source = self.counter_source(current)?;
            let instruction = self
                .loan
                .binding
                .resolve_instruction(source)
                .cloned()
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            match instruction {
                Instruction::Label { .. } => {
                    if let Some(outcome) = self.enter_counter_source(source, &instruction)? {
                        return self.stop_counter_boundary(outcome).map(Some);
                    }
                    let process = &self.loan.original.process;
                    if process.debugger_entry_pending()
                        || process
                            .resident_stateless_bif
                            .as_ref()
                            .is_some_and(|holder| {
                                holder.resume_ip == current
                                    && (holder.site
                                        == ResidentStatelessBifSite::NifStartBifIntercept
                                        || holder.target
                                            == ResidentBifTarget::RuntimeDebuggerNotify)
                            })
                    {
                        // The paid Label still owns debugger entry or its
                        // canonical BIF interception. Ordinary dispatch must
                        // perform that marker before the counter region moves on.
                        return self
                            .stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect)
                            .map(Some);
                    }
                    let next = self.counter_source(current + 1)?;
                    self.mark_counter_position(next, None)?;
                }
                Instruction::Line { .. } => {
                    if let Some(outcome) = self.enter_counter_source(source, &instruction)? {
                        return self.stop_counter_boundary(outcome).map(Some);
                    }
                    let next = self.counter_source(current + 1)?;
                    self.mark_counter_position(next, None)?;
                }
                _ => {
                    if let Some(outcome) = self.enter_counter_source(source, &instruction)? {
                        return self.stop_counter_boundary(outcome).map(Some);
                    }
                    return self
                        .stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect)
                        .map(Some);
                }
            }
        }
    }

    fn begin_counter_role(
        &mut self,
        role: dreamvm_native_statepoint::CounterLoopSiteRole,
    ) -> Result<Option<(dreamvm_ir::InstructionSource, Instruction)>, NativeLocalCallEntryRefusal>
    {
        let source = self.loan.plan.site(role);
        if self.advance_counter_markers_to(source)?.is_some() {
            return Ok(None);
        }
        let instruction = self
            .loan
            .binding
            .resolve_instruction(source)
            .cloned()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        Ok(Some((source, instruction)))
    }

    fn charge_counter_role(
        &mut self,
        role: dreamvm_native_statepoint::CounterLoopSiteRole,
        instruction: &Instruction,
    ) -> Result<
        Result<dreamvm_ir::InstructionSource, NativeCounterLoopStep>,
        NativeLocalCallEntryRefusal,
    > {
        let source = self.loan.plan.site(role);
        if self
            .loan
            .binding
            .resolve_instruction(source)
            .is_none_or(|actual| actual != instruction)
        {
            return Ok(Err(
                self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect)?
            ));
        }
        if let Some(outcome) = self.enter_counter_source(source, instruction)? {
            return Ok(Err(self.stop_counter_boundary(outcome)?));
        }
        Ok(Ok(source))
    }

    fn complete_counter_source(
        &mut self,
        source: dreamvm_ir::InstructionSource,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let next = self.counter_source(source.offset.index() + 1)?;
        self.mark_counter_position(next, None)
    }

    fn counter_call_has_live_hooks(
        &self,
        sessions: &dreamvm_trace::registry::SessionMap,
        module: &str,
        function: &str,
        arity: u32,
    ) -> bool {
        // Ordinary dispatch checks module breakpoints before invoking a
        // resolved MFA. Conservatively return to the exact paid source boundary
        // whenever any module is interpreted.
        if dreamvm_bif_erlang::breakpoint::any_breakpoint_active() {
            return true;
        }
        let process = &*self.loan.original.process;
        if process.trace_flags & dreamvm_trace::flags::TRACE_CALLS != 0
            || process.save_calls_depth.is_some()
            || process.selected_call_trace.is_some()
            || process.selected_completed_call_trace_entry.is_some()
        {
            return true;
        }

        let covers_target = |key: &dreamvm_trace::registry::MfaKey| {
            (key.module == module || key.module == "$all$")
                && (key.function == function || key.function == "$all$")
                && (key.arity == arity || key.arity == u32::MAX)
        };
        sessions.0.values().any(|registry| {
            registry.meta_patterns.keys().any(covers_target)
                || (registry
                    .selected_tracees
                    .get(&process.pid)
                    .is_some_and(|(flags, _, _)| flags & dreamvm_trace::flags::TRACE_CALLS != 0)
                    && (registry.local_patterns.keys().any(covers_target)
                        || registry.patterns.keys().any(covers_target)))
        }) || self
            ._vm_registries
            .sessions_with_call_count
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
            || self
                ._vm_registries
                .sessions_with_call_time
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
            || self
                ._vm_registries
                .sessions_with_call_memory
                .load(std::sync::atomic::Ordering::Relaxed)
                != 0
    }

    /// Prepare the original guard and productive frame up to the fixed CallExt.
    ///
    /// Every source debit, poll, literal move, and Y-root write remains ordered
    /// as in the sealed plan. A zero count follows the exact `ok` Return path.
    pub fn prepare_iteration(
        &mut self,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        self.prepare_iteration_inner()
    }

    /// Enter the selected CallExt at its exact paid source phase.
    ///
    /// The exact loaded BIF runs once through the original stateless holder.
    /// Its ordinary fixed `ok` result is consumed and the same holder storage
    /// is recycled for the next generated iteration. Other callback outcomes
    /// transfer their original one-shot invocation to canonical settlement.
    pub fn counter_call(&mut self) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        self.counter_call_inner()
    }

    /// Decrement, restore/deallocate, qualify CallOnly, and stage the next loop
    /// iteration while retaining the emitted body's direct backedge.
    pub fn finish_iteration(
        &mut self,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        self.finish_iteration_inner()
    }

    fn prepare_iteration_inner(
        &mut self,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::CounterLoopSiteRole as Role;

        if self.escape.output.is_some() || self.loan.original.published {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        // Unsupported or nonpositive values stay in ordinary bytecode before
        // the guard is charged. Zero is handled without reading X0, matching
        // the source clause even when its reference argument is invalid.
        let count_word = match self
            .loan
            .original
            .process
            .resident_process_word(Register::X(1))
        {
            Ok(word) => word,
            Err(_) => {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
        };
        let count = match self.loan.original.read(count_word) {
            Ok(NativeIntegerSlot::Small(value)) if value >= 0 => value,
            _ => {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
        };

        let entry_guard = self.loan.plan.site(Role::EntryGuard);
        if self.advance_counter_markers_to(entry_guard)?.is_some() {
            return Ok(NativeCounterLoopStep::Stop);
        }
        let instruction = self
            .loan
            .binding
            .resolve_instruction(entry_guard)
            .cloned()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let guard_supported = match &instruction {
            Instruction::IsEqExact { a, b, .. } => {
                matches!(
                    (a, b),
                    (Operand::Register(Register::X(1)), Operand::Literal(value))
                        | (Operand::Literal(value), Operand::Register(Register::X(1)))
                        if matches!(value.as_ref(), ModuleValue::Small(0))
                )
            }
            Instruction::SelectVal { src, cases, .. } => {
                src == &Operand::Register(Register::X(1))
                    && cases.len() == 1
                    && matches!(cases.first(), Some((ModuleValue::Small(0), _)))
            }
            _ => false,
        };
        if !guard_supported {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        if let Some(outcome) = self.enter_counter_source(entry_guard, &instruction)? {
            return self.stop_counter_boundary(outcome);
        }
        let is_zero = count == 0;
        let branch_start = match &instruction {
            Instruction::IsEqExact { fail, .. } => {
                if is_zero {
                    entry_guard.offset.index() + 1
                } else {
                    *self
                        .loan
                        .binding
                        .module()
                        .label_offsets
                        .get(fail)
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?
                }
            }
            Instruction::SelectVal { fail, cases, .. } => {
                if is_zero {
                    let (_, label) = cases
                        .first()
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                    *self
                        .loan
                        .binding
                        .module()
                        .label_offsets
                        .get(label)
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?
                } else {
                    *self
                        .loan
                        .binding
                        .module()
                        .label_offsets
                        .get(fail)
                        .ok_or(NativeLocalCallEntryRefusal::Publication)?
                }
            }
            _ => return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect),
        };
        let branch_start = self.counter_source(branch_start)?;
        self.mark_counter_position(branch_start, None)?;

        if is_zero {
            let Some((source, instruction)) = self.begin_counter_role(Role::ZeroResult)? else {
                return Ok(NativeCounterLoopStep::Stop);
            };
            let Instruction::Move {
                src: Operand::Literal(value),
                dst: Register::X(0),
            } = &instruction
            else {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            };
            let ModuleValue::Atom(atom) = value.as_ref() else {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            };
            if self
                .loan
                .binding
                .module()
                .atom(*atom)
                .is_none_or(|name| name.as_str() != "ok")
            {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
            if let Err(step) = self.charge_counter_role(Role::ZeroResult, &instruction)? {
                return Ok(step);
            }
            let word = dreamvm_process::ProcessTermContext::new(self.loan.original.scope)
                .atom_word(&self.ok_atom_index)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            self.loan
                .original
                .process
                .write_process_word(Register::X(0), word)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            self.complete_counter_source(source)?;

            let Some((_, instruction)) = self.begin_counter_role(Role::ZeroReturn)? else {
                return Ok(NativeCounterLoopStep::Stop);
            };
            if !matches!(&instruction, Instruction::Return) {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
            if let Err(step) = self.charge_counter_role(Role::ZeroReturn, &instruction)? {
                return Ok(step);
            }
            let request = self.loan.original.prepare_paid_term_return()?;
            return self.stop_counter_boundary(NativeCounterLoopOutcome::Return(request));
        }

        for role in [
            Role::FrameAllocate,
            Role::SaveCount,
            Role::SaveReference,
            Role::SetDelta,
            Role::SetCounterIndex,
        ] {
            let Some((source, instruction)) = self.begin_counter_role(role)? else {
                return Ok(NativeCounterLoopStep::Stop);
            };
            if let Err(step) = self.charge_counter_role(role, &instruction)? {
                return Ok(step);
            }
            match (&instruction, role) {
                (
                    Instruction::Allocate {
                        stack_need: 2,
                        live,
                    },
                    Role::FrameAllocate,
                ) => {
                    let process = &mut *self.loan.original.process;
                    process.record_gc_live(u32::from(*live));
                    if P::ALLOW_PREEMPTION && !dreamvm_gc::request_young_capacity(3) {
                        return self
                            .stop_counter_boundary(NativeCounterLoopOutcome::YieldBeforeEffect);
                    }
                    process.open_y_frame(2);
                }
                (
                    Instruction::Move {
                        src: Operand::Register(Register::X(1)),
                        dst: Register::Y(0),
                    },
                    Role::SaveCount,
                ) => {
                    let word = self
                        .loan
                        .original
                        .process
                        .resident_process_word(Register::X(1))
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                    self.loan
                        .original
                        .process
                        .write_process_word(Register::Y(0), word)
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                }
                (
                    Instruction::Move {
                        src: Operand::Register(Register::X(0)),
                        dst: Register::Y(1),
                    },
                    Role::SaveReference,
                ) => {
                    let word = self
                        .loan
                        .original
                        .process
                        .resident_process_word(Register::X(0))
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                    self.loan
                        .original
                        .process
                        .write_process_word(Register::Y(1), word)
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                }
                (
                    Instruction::Move {
                        src: Operand::Literal(value),
                        dst: Register::X(destination),
                    },
                    Role::SetDelta | Role::SetCounterIndex,
                ) if matches!(value.as_ref(), ModuleValue::Small(1))
                    && ((*destination == 2 && role == Role::SetDelta)
                        || (*destination == 1 && role == Role::SetCounterIndex)) =>
                {
                    let word = self
                        .loan
                        .original
                        .scope
                        .small(1)
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                    self.loan
                        .original
                        .process
                        .write_process_word(Register::X(*destination), word)
                        .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
                }
                _ => return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect),
            }
            self.complete_counter_source(source)?;
        }

        let call_source = self.loan.plan.site(Role::CounterCall);
        if let Some(step) = self.advance_counter_markers_to(call_source)? {
            return Ok(step);
        }
        self.mark_counter_position(call_source, None)?;
        Ok(NativeCounterLoopStep::Continue)
    }

    fn counter_call_inner(&mut self) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::CounterLoopSiteRole::CounterCall;

        let Some((source, instruction)) = self.begin_counter_role(CounterCall)? else {
            return Ok(NativeCounterLoopStep::Stop);
        };
        let Instruction::CallExt { arity: 3, dest } = &instruction else {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        };
        if dest.arity != 3
            || dest.bif_ref() != Some(self.loan.bif)
            || dest.process_bif_index().is_some()
            || self.loan.table.requires_wrapper(self.loan.bif)
        {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        if let Err(step) = self.charge_counter_role(CounterCall, &instruction)? {
            return Ok(step);
        }
        let vm = self._vm_registries;
        let trace_sessions = vm
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.counter_call_has_live_hooks(&trace_sessions, "counters", "add", 3) {
            drop(trace_sessions);
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }

        // `counters` is outside the fixed ordered-intercept module set. Keep
        // the static-row, wrapper, trace and save-calls checks above at the
        // original CallExt boundary before creating the ordinary holder.
        let ok_atom = self
            .loan
            .table
            .selected_nonreplayable_fixed_return_atom(self.loan.bif)
            .filter(|atom| atom.as_str() == "ok")
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let ok_word = dreamvm_process::ProcessTermContext::new(self.loan.original.scope)
            .atom_word(&self.ok_atom_index)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;

        let lender = self.loan.original.request.owner.shared_dispatch_borrow();
        let operands = [
            Operand::Register(Register::X(0)),
            Operand::Register(Register::X(1)),
            Operand::Register(Register::X(2)),
        ];
        let request = match self
            .loan
            .original
            .process
            .prepare_resident_stateless_bif_operands(
                self.loan.bif,
                ResidentStatelessBifSite::CallExt,
                Register::X(0),
                Label::NO_FAIL,
                false,
                lender.shared(),
                &operands,
                None,
            ) {
            Err(InterpError::StatelessBifDispatchRequested { request }) => request,
            Err(error) => {
                drop(trace_sessions);
                return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(error));
            }
            Ok(()) => {
                drop(trace_sessions);
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
        };
        if request.target() != ResidentBifTarget::Stateless(self.loan.bif)
            || request.site() != ResidentStatelessBifSite::CallExt
            || request.destination != Register::X(0)
            || request.fail != Label::NO_FAIL
            || request.tail
            || !request.literal_slots().is_empty()
        {
            drop(trace_sessions);
            return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(
                InterpError::StatelessBifDispatchRequested { request },
            ));
        }
        let target = match self
            .loan
            .original
            .process
            .prepare_resident_stateless_bif(&request)
        {
            Ok(target) => target,
            Err(failure) => {
                drop(trace_sessions);
                return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(
                    InterpError::StatelessBifDispatchFailed(failure),
                ));
            }
        };
        let invocation = match self.loan.original.process.invoke_resident_stateless_bif(
            target,
            self.loan.original.scope,
            self.loan.table,
            Some(ok_atom),
        ) {
            Ok(invocation) => invocation,
            Err(failure) => {
                // The exact selected row cannot return a dispatch refusal
                // after its counter update. Treat an unexpected refusal as a
                // terminal dispatch failure, never as permission to replay.
                drop(trace_sessions);
                return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(
                    InterpError::StatelessBifDispatchFailed(failure),
                ));
            }
        };
        // A returned callback outcome is already post-effect for this
        // nonreplayable row, including exception, trap, and retained
        // outcomes. Every such outcome must leave at the exact successor
        // source and settle from this invocation without replaying CallExt.
        self.effect_committed = true;
        drop(trace_sessions);

        let successful_return = matches!(
            &invocation,
            ResidentStatelessBifInvocation::Synchronous {
                terminal: ResidentStatelessBifStagedTerminal::ReturnAtom(atom),
                retained_pins,
            } if atom.as_str() == "ok" && retained_pins.is_empty()
        );
        if !successful_return {
            self.mark_counter_position(self.counter_source(source.offset.index() + 1)?, None)?;
            return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(
                InterpError::StatelessBifSettlementReady {
                    request,
                    invocation,
                },
            ));
        }

        let owner = self
            .loan
            .original
            .process
            .resident_stateless_bif
            .take()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let vacant = match owner.try_retire_counter_loop_success(
            request.generation,
            self.loan.bif,
            source.offset.index(),
            &lender,
        ) {
            Ok(vacant) => vacant,
            Err(owner) => {
                self.loan.original.process.resident_stateless_bif = Some(owner);
                self.mark_counter_position(self.counter_source(source.offset.index() + 1)?, None)?;
                return self.stop_counter_boundary(NativeCounterLoopOutcome::Pending(
                    InterpError::StatelessBifSettlementReady {
                        request,
                        invocation,
                    },
                ));
            }
        };
        self.loan.original.process.stateless_vacant = Some(vacant);
        self.loan
            .original
            .process
            .write_process_word(Register::X(0), ok_word)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;

        let successor = self.counter_source(source.offset.index() + 1)?;
        self.mark_counter_position(successor, None)?;
        use std::sync::atomic::Ordering;
        let fcalls = self.loan.original.process.fcalls;
        let observed = self
            .loan
            .original
            .process
            .native_local_call
            .active
            .as_ref()
            .ok_or(NativeLocalCallEntryRefusal::Stale)?
            .observed;
        if P::ALLOW_PREEMPTION
            && (P::YieldStrategy::should_yield(fcalls)
                || self.steps >= SLOT_STEP_CAP
                || dreamvm_gc::young_alloc_pressure())
        {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::YieldAfterEffect);
        }
        if self.epoch.load(Ordering::Acquire) != observed {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::InterruptAfterEffect);
        }
        Ok(NativeCounterLoopStep::Continue)
    }

    fn finish_iteration_inner(
        &mut self,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        use dreamvm_native_statepoint::CounterLoopSiteRole as Role;

        if self.escape.output.is_some() || self.loan.original.published || !self.effect_committed {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let Some((decrement_source, decrement)) = self.begin_counter_role(Role::Decrement)? else {
            return Ok(NativeCounterLoopStep::Stop);
        };
        let Instruction::GcBif2 {
            fail,
            live,
            bif,
            a,
            b,
            dst,
        } = &decrement
        else {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        };
        let subtraction = self.loan.table.lookup("erlang", "-", 2);
        if *fail != Label::NO_FAIL
            || a != &Operand::Register(Register::Y(0))
            || !matches!(b, Operand::Literal(value) if matches!(value.as_ref(), ModuleValue::Small(1)))
            || *dst != Register::X(1)
            || subtraction != Some(*bif)
            || self.loan.table.selected_small_arithmetic_operator(*bif) != Some("-")
        {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        self.loan.original.process.record_gc_live(*live);
        if let Err(step) = self.charge_counter_role(Role::Decrement, &decrement)? {
            return Ok(step);
        }
        let count_word = match self
            .loan
            .original
            .process
            .resident_process_word(Register::Y(0))
            .ok()
            .and_then(|word| self.loan.original.read(word).ok())
        {
            Some(NativeIntegerSlot::Small(value)) if value > 0 => value,
            // Unsupported arithmetic resumes at the already-paid GcBif2.
            // The preceding selected counters:add result remains committed.
            _ => {
                return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
            }
        };
        let next_count = count_word
            .checked_sub(1)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let next_count_word = self
            .loan
            .original
            .scope
            .small(next_count)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        self.loan
            .original
            .process
            .write_process_word(Register::X(1), next_count_word)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        self.complete_counter_source(decrement_source)?;

        let Some((restore_source, restore)) = self.begin_counter_role(Role::RestoreReference)?
        else {
            return Ok(NativeCounterLoopStep::Stop);
        };
        if !matches!(
            &restore,
            Instruction::Move {
                src: Operand::Register(Register::Y(1)),
                dst: Register::X(0),
            }
        ) {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        if let Err(step) = self.charge_counter_role(Role::RestoreReference, &restore)? {
            return Ok(step);
        }
        let reference = self
            .loan
            .original
            .process
            .resident_process_word(Register::Y(1))
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        self.loan
            .original
            .process
            .write_process_word(Register::X(0), reference)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        self.complete_counter_source(restore_source)?;

        let Some((deallocate_source, deallocate)) =
            self.begin_counter_role(Role::FrameDeallocate)?
        else {
            return Ok(NativeCounterLoopStep::Stop);
        };
        if !matches!(&deallocate, Instruction::Deallocate { n: 2 })
            || !self
                .loan
                .binding
                .module()
                .is_source_atomic_tail_call_deallocation(deallocate_source.offset.index())
            || self.loan.original.process.y_top < 2
        {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        if let Err(step) = self.charge_counter_role(Role::FrameDeallocate, &deallocate)? {
            return Ok(step);
        }
        {
            let process = &mut *self.loan.original.process;
            process.retire_atomic_tail_y_slots(2);
            process.y_top = process.y_top.saturating_sub(2);
            process.scrub_unrestorable_y_tail();
            process.shrink_stack_words(3);
        }
        self.complete_counter_source(deallocate_source)?;

        let Some((_, tail_call)) = self.begin_counter_role(Role::TailCall)? else {
            return Ok(NativeCounterLoopStep::Stop);
        };
        let Instruction::CallOnly { arity: 2, label } = &tail_call else {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        };
        let function_entry = self.loan.plan.execution().source.entry;
        let function_mfa = self.loan.plan.execution().function.clone();
        let module = self.loan.binding.module();
        let Some(target_ip) = module.label_offsets.get(label).copied() else {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        };
        let Some(target) = module.function_at_ip(target_ip) else {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        };
        if *label != function_entry
            || function_mfa.arity != 2
            || target.entry != *label
            || target.arity != 2
            || module
                .atom(target.name)
                .is_none_or(|name| name.as_str() != function_mfa.function.as_str())
            || module
                .atom(module.name)
                .is_none_or(|name| name.as_str() != function_mfa.module.as_str())
        {
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        if let Err(step) = self.charge_counter_role(Role::TailCall, &tail_call)? {
            return Ok(step);
        }

        // This self-tail call is the generated region's recursive edge. Any
        // live ordinary call route, breakpoint, save-calls observer, or BIF
        // entry target resumes the exact paid CallOnly instead of skipping
        // the ordinary callee boundary.
        let trace_sessions = self
            ._vm_registries
            .trace
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.counter_call_has_live_hooks(
            &trace_sessions,
            function_mfa.module.as_str(),
            function_mfa.function.as_str(),
            function_mfa.arity,
        ) || self
            .loan
            .table
            .lookup(
                function_mfa.module.as_str(),
                function_mfa.function.as_str(),
                function_mfa.arity,
            )
            .is_some()
        {
            drop(trace_sessions);
            return self.stop_counter_boundary(NativeCounterLoopOutcome::BeforeEffect);
        }
        drop(trace_sessions);

        let nil = self.loan.original.process.nil_word;
        for slot in self.loan.original.process.x_regs.iter_mut().skip(2) {
            *slot = nil;
        }
        let entry_source = self.counter_source(target_ip)?;
        self.mark_counter_position(entry_source, None)?;
        self.prepare_iteration_inner()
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
        epoch: &std::sync::atomic::AtomicU64,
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
        if let Some(stop) = charge_and_poll_term_site(self.original.process, epoch, &site, steps)? {
            return Ok(stop);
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
    'plan,
    P: SchedulingPolicy,
> {
    loan: &'services mut NativeTermControlLoan<'scope, 'loan, 'heap, 'plan, P>,
    workspace: &'services mut PreparedLexicalSemanticWorkspace,
    read_used_this_lease: &'services mut bool,
    lease: &'services SchedulerTermLease,
    identity_domain: &'services dreamvm_term::VmIdentityDomain,
    atoms: &'services dreamvm_atom_table::AtomTable,
    escape: NativeTermControlInvocationEscape,
    steps: u32,
    epoch: &'services std::sync::atomic::AtomicU64,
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
        workspace: &'services mut PreparedLexicalSemanticWorkspace,
        read_used_this_lease: &'services mut bool,
        lease: &'services SchedulerTermLease,
        identity_domain: &'services dreamvm_term::VmIdentityDomain,
        atoms: &'services dreamvm_atom_table::AtomTable,
        epoch: &'services std::sync::atomic::AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        if !workspace.is_clear()
            || workspace.has_instruction_barrier()
            || !lease.belongs_to_vm(identity_domain)
            || !core::ptr::eq(epoch, loan.original.code_epoch())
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
            read_used_this_lease,
            lease,
            identity_domain,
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
    pub fn source_ordinal(&self) -> Option<u32> {
        self.loan
            .plan
            .sites()
            .iter()
            .position(|site| {
                site.source.offset.index() == self.loan.original.process.ip
                    && site.source.function == self.loan.plan.execution().source
            })
            .and_then(|ordinal| u32::try_from(ordinal).ok())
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

    fn consume_exact_guard(
        &mut self,
        site: dreamvm_native_statepoint::TermControlSite,
    ) -> Result<NativeTermControlResult, NativeLocalCallEntryRefusal> {
        if let Some(stop) =
            charge_and_poll_term_site(self.loan.original.process, self.epoch, &site, self.steps)?
        {
            return Ok(stop);
        }
        let owner = self.loan.original.request.owner.shared_dispatch_borrow();
        let instruction = self
            .loan
            .binding
            .resolve_instruction(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let (fail, a, b, negate) = match instruction {
            Instruction::IsEqExact { fail, a, b } => (*fail, a, b, false),
            Instruction::IsNeExact { fail, a, b } => (*fail, a, b, true),
            _ => return Ok(NativeTermControlResult::BeforeInstructionDeopt),
        };
        let process = &mut *self.loan.original.process;
        let terms = dreamvm_process::ProcessTermContext::new(self.loan.original.scope);
        let mut context = ProcessBifLexicalSemantics {
            workspace: self.workspace,
            read_used_this_lease: self.read_used_this_lease,
        };
        let mut fcalls = process.fcalls;
        let source_ip = process.ip;
        let result = shared_selected_equality(
            process,
            owner.activated_module(),
            &terms,
            &mut context,
            self.lease,
            self.identity_domain,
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
            self.loan
                .plan
                .sites()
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
        if self.escape.output.is_some()
            || self.escape.panic.is_some()
            || self.loan.original.published
        {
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
                let process = &mut *self.loan.original.process;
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
                let stop = if P::ALLOW_PREEMPTION
                    && (P::YieldStrategy::should_yield(process.fcalls)
                        || self.steps >= SLOT_STEP_CAP
                        || dreamvm_gc::young_alloc_pressure())
                {
                    NativeTermControlResult::BudgetBeforeInstruction
                } else if self.epoch.load(std::sync::atomic::Ordering::Acquire) != state.observed {
                    NativeTermControlResult::EpochBeforeInstruction
                } else {
                    NativeTermControlResult::BeforeInstructionDeopt
                };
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
                    operation: dreamvm_native_statepoint::TermControlOperation::ExactEqualityGuard,
                    ..
                }
            ) {
                self.loan
                    .qualify_site(ordinal, opcode_debit, poll_before_operation)?;
                self.consume_exact_guard(site)?
            } else {
                self.loan.consume_site(
                    ordinal,
                    opcode_debit,
                    poll_before_operation,
                    self.steps,
                    self.epoch,
                    self.workspace,
                    self.lease,
                    self.identity_domain,
                    |atom: erly_symbols::Atom| self.atoms.intern(atom.as_str()),
                )?
            }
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
        if self.escape.output.is_some()
            || self.escape.panic.is_some()
            || self.loan.original.published
            || !self.workspace.is_clear()
            || self.workspace.has_instruction_barrier()
            || !self.lease.belongs_to_vm(self.identity_domain)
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
        let owner = self.loan.original.request.owner.shared_dispatch_borrow();
        let epoch = self.epoch;
        let process = &mut *self.loan.original.process;
        self.steps = self.steps.saturating_add(1);
        if let Some(stop) = charge_and_poll_term_site(process, epoch, &first, self.steps)? {
            let step = if matches!(stop, NativeTermControlResult::BudgetBeforeInstruction) {
                NativeTermControlStep::Yield
            } else {
                NativeTermControlStep::Interrupt
            };
            self.escape.output = Some(stop);
            return Ok(step);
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
                self.escape.output = Some(NativeTermControlResult::Pending(
                    InterpError::RegisterOutOfBounds { reg: source },
                ));
                return Ok(NativeTermControlStep::Terminal);
            }
        };
        let steps = &mut self.steps;
        let result = self
            .loan
            .original
            .scope
            .with_term_ref(word, |term| -> Result<_, InterpError> {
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
                    return Ok((failure.ok_or(InterpError::MalformedLexicalOperand)?, None));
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
                let prepared_destination = process.reserve_operand_destination(destination)?;
                let continuation_ip = process
                    .ip
                    .checked_add(1)
                    .ok_or(TupleElementProjectionFailure::DestinationReservation)?;
                let mut output = process.nil_word;
                match term.project_tuple_element_into(index as usize, &mut output) {
                    Ok(true) => {}
                    Ok(false) => return Err(ProcessImpl::<P>::tuple_element_source_error(false)),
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
            })
            .map_err(|_| InterpError::MalformedLexicalOperand)
            .and_then(core::convert::identity);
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
        self.loan.original.published = true;
        Some(core::mem::take(&mut self.escape))
    }
}
