//! Complete source-bound counter-loop execution under the original dispatcher.
//!
//! Generated code keeps only the loop counter and source accounting in scalar
//! form. The original process remains the only term/root owner, and the one
//! CallExt site returns to its canonical dispatcher on every iteration.

use super::*;
use dreamvm_ir::CompilerExecutionBinding;
use dreamvm_native_statepoint::{CounterLoopPlan, CounterLoopRole, CounterLoopSite};
use std::sync::atomic::{AtomicU64, Ordering};

/// Boundary actions in the private ABI 3.2 entry protocol.
#[doc(hidden)]
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCounterLoopBoundaryMode {
    /// Run the one initial canonical Allocate after its SSA receipt.
    EntryAllocate = 0,
    /// Publish one exact paid before-instruction stop.
    StopBeforeSource = 1,
    /// Resume at the canonical base-case Move and Return with no frame.
    CanonicalBase = 2,
}

/// Typed result for generated counter-loop entry and helper calls.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeCounterLoopStep {
    /// The original CallExt completed for the exact same owner and successor.
    Continue,
    /// The original dispatcher retained a request for scheduler settlement.
    Pending,
    /// The original operation completed on a terminal interpreter path.
    Terminal,
    /// The emitted source or receipt did not match the retained plan.
    ProtocolFailure,
    /// Resume ordinary bytecode at the exact source before its effect.
    BeforeInstructionDeopt,
    /// The original reduction, source-step, or young-pressure poll fired.
    Budget,
    /// The original code epoch changed before the source effect.
    CodeEpoch,
    /// The original entry or callback custody no longer matches.
    Refused,
    /// Canonical execution changed owner or source after an effect.
    AfterEffectHandoff,
    /// A selected trace-pattern publication changed before CallOnly.
    TraceGeneration,
}

/// Original result held until the scheduler restores the dispatch owner.
#[doc(hidden)]
pub enum NativeCounterLoopResult {
    /// Pending or terminal request from the original CallExt dispatcher.
    Pending(InterpError),
    /// Canonical dispatch completed an effect and requests a source handoff.
    AfterEffectHandoff { pending: Option<InterpError> },
    /// The exact source poll stopped before its operation.
    BudgetBeforeInstruction,
    /// The original code epoch changed before source effects.
    CodeEpochBeforeInstruction,
    /// Trace-pattern publication changed before the hidden CallOnly edge.
    TraceGenerationBeforeInstruction,
    /// The source no longer matches the bound plan.
    BeforeInstructionDeopt,
}

/// One-shot native escape and caught framework panic.
#[doc(hidden)]
#[derive(Default)]
pub struct NativeCounterLoopInvocationEscape {
    output: Option<NativeCounterLoopResult>,
    panic: Option<Box<dyn core::any::Any + Send>>,
}

impl NativeCounterLoopInvocationEscape {
    /// Transfer the original result and panic custody exactly once.
    pub fn into_parts(
        self,
    ) -> (
        Option<NativeCounterLoopResult>,
        Option<Box<dyn core::any::Any + Send>>,
    ) {
        (self.output, self.panic)
    }
}

/// Scalar values loaded from the original entry registers for the ABI prefix.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NativeCounterLoopScalars {
    /// The positive canonical Small value originally in X1.
    pub small_counter: i64,
    /// Remaining reductions after all original bytecode before entry.
    pub fcalls: i32,
    /// Invocation-local source count.
    pub steps: u32,
    /// Sticky young allocation pressure observed at entry.
    pub young_pressure: u32,
}

/// A bound complete source plan beside the original Dispatcher loan.
#[doc(hidden)]
pub struct NativeCounterLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan, P: SchedulingPolicy> {
    original: &'scope mut NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>,
    plan: &'plan CounterLoopPlan,
    binding: CompilerExecutionBinding<'loan, 'plan>,
}

impl<'loan, 'dispatch, 'heap, P: SchedulingPolicy>
    NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>
{
    /// Bind one exact whole-loop plan to this accepted original call.
    ///
    /// # Errors
    /// Refuses a different callable generation, entry mode, or function.
    pub fn with_counter_loop_plan<'plan, R>(
        &mut self,
        plan: &'plan CounterLoopPlan,
        callback: impl FnOnce(NativeCounterLoopLoan<'_, 'loan, 'dispatch, 'heap, 'plan, P>) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let request = self.request;
        let binding = plan
            .execution()
            .bind(request.owner.module())
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let Some(entry_ip) = plan
            .sites()
            .get(plan.entry() as usize)
            .map(|site| site.source.offset.index())
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let matches = self.with_process_state(|process, request, _published| {
            let Some(state) = process.native_local_call.active.as_ref() else {
                return false;
            };
            request.entry_mode == NativeLocalCallEntryMode::CounterLoop
                && state.entry_mode == NativeLocalCallEntryMode::CounterLoop
                && state.generation == request.generation
                && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                && state.source.function == plan.execution().source
                && state.entry_ip == entry_ip
        })?;
        if !matches {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(callback(NativeCounterLoopLoan {
            original: self,
            plan,
            binding,
        }))
    }
}

/// Invocation services retained for the complete synchronous native body.
///
/// The original Dispatcher remains borrowed for the whole call. Generated
/// code receives this scope only through its private opaque frame prefix.
#[doc(hidden)]
pub struct NativeCounterLoopInvocationScope<
    'services,
    'scope,
    'loan,
    'heap,
    'dispatch,
    'plan,
    P: SchedulingPolicy,
> {
    loan: &'services mut NativeCounterLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan, P>,
    epoch: &'services AtomicU64,
    trace_generation: &'services AtomicU64,
    captured_trace_generation: u64,
    initial_gc_live_hint: Option<u16>,
    initial_counter: Option<i64>,
    steps: u32,
    allocation_succeeded: bool,
    reference_slot_written: bool,
    escape: NativeCounterLoopInvocationEscape,
}

impl<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan, P: SchedulingPolicy>
    NativeCounterLoopInvocationScope<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan, P>
{
    /// Borrow the original dispatcher and validate both live epochs.
    ///
    /// # Errors
    /// Refuses a stale entry, absent trace registry, or foreign code epoch.
    pub fn new_with_process_bif_context(
        loan: &'services mut NativeCounterLoopLoan<'scope, 'loan, 'dispatch, 'heap, 'plan, P>,
        epoch: &'services AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        let trace_generation = loan
            .original
            .dispatcher
            .proc_ctx
            .as_deref()
            .and_then(|context| context.vm_registries)
            .map(|vm| &vm.selected_trace_pattern_generation)
            .ok_or(NativeLocalCallEntryRefusal::Stale)?;
        let source_function = loan.plan.execution().source;
        let (valid, initial_gc_live_hint, captured_trace_generation) = loan
            .original
            .with_process_state(|process, request, _published| {
                let state = process.native_local_call.active.as_ref();
                (
                    state.is_some_and(|state| {
                        state.entry_mode == NativeLocalCallEntryMode::CounterLoop
                            && state.generation == request.generation
                            && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                            && state.source.function == source_function
                    }) && core::ptr::eq(epoch, process.code_load_epoch().as_atomic()),
                    process.gc_live_hint,
                    state.map_or(0, |state| state.observed_trace_pattern_generation),
                )
            })?;
        if !valid {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let steps = loan.original.request.slot_steps();
        Ok(Self {
            loan,
            epoch,
            trace_generation,
            captured_trace_generation,
            initial_gc_live_hint,
            initial_counter: None,
            steps,
            allocation_succeeded: false,
            reference_slot_written: false,
            escape: NativeCounterLoopInvocationEscape::default(),
        })
    }

    /// Return the sealed source plan for prefix construction.
    #[must_use]
    pub fn plan(&self) -> &'plan CounterLoopPlan {
        self.loan.plan
    }

    /// Observe whether a code prefix names this exact plan object.
    #[must_use]
    pub fn matches_plan(&self, plan: &CounterLoopPlan) -> bool {
        core::ptr::eq(self.loan.plan, plan)
    }

    /// Original code epoch atomic used by generated source polls.
    #[must_use]
    pub fn code_epoch(&self) -> &'services AtomicU64 {
        self.epoch
    }

    /// Original selected trace-pattern generation atomic.
    #[must_use]
    pub fn trace_pattern_generation(&self) -> &'services AtomicU64 {
        self.trace_generation
    }

    /// Generation captured while the original admission trace guard was held.
    #[must_use]
    pub fn captured_trace_pattern_generation(&self) -> u64 {
        self.captured_trace_generation
    }

    /// Load only the decoded Small scalar and original poll values.
    ///
    /// # Errors
    /// Refuses a non-Small entry or missing original X1 register.
    pub fn initial_scalars(
        &mut self,
    ) -> Result<NativeCounterLoopScalars, NativeLocalCallEntryRefusal> {
        let steps = self.steps;
        let mut initial_counter = None;
        let result = self.loan.original.with_term_context(|process, terms| {
            let word = process
                .x_regs
                .get(1)
                .copied()
                .ok_or(NativeLocalCallEntryRefusal::Slot)?;
            let mut small = None;
            terms
                .with_term_ref(word, &mut |term| small = term.as_small())
                .map_err(|_| NativeLocalCallEntryRefusal::Slot)?;
            let small_counter = small.ok_or(NativeLocalCallEntryRefusal::Slot)?;
            if small_counter <= 0 {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
            initial_counter = Some(small_counter);
            Ok(NativeCounterLoopScalars {
                small_counter,
                fcalls: process.fcalls,
                steps,
                young_pressure: u32::from(dreamvm_gc::young_alloc_pressure()),
            })
        })??;
        self.initial_counter = initial_counter;
        Ok(result)
    }

    /// Canonically dispatch exactly one original counters:add/3 CallExt.
    ///
    /// The generated receipt already paid the source. This publishes that
    /// paid phase before the original dispatcher checks its owner/source join.
    pub fn call_ext(
        &mut self,
        ordinal: u32,
        small_counter: i64,
        fcalls: i32,
        steps: u32,
        young_pressure: u32,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        let site = self.qualified_site(ordinal, CounterLoopRole::CallExt)?;
        self.materialize_paid_source(&site, small_counter, fcalls, steps)?;
        if self.budget_fired(fcalls, steps, young_pressure) {
            self.publish_slot_steps(steps.saturating_sub(1));
            self.seat(NativeCounterLoopResult::BudgetBeforeInstruction);
            return Ok(NativeCounterLoopStep::Budget);
        }
        let observed = self.observed_code_epoch()?;
        if self.epoch.load(Ordering::Acquire) != observed {
            self.publish_slot_steps(steps.saturating_sub(1));
            self.seat(NativeCounterLoopResult::CodeEpochBeforeInstruction);
            return Ok(NativeCounterLoopStep::CodeEpoch);
        }
        let next_ip = site
            .source
            .offset
            .index()
            .checked_add(1)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let outcome =
            self.loan
                .original
                .dispatch_call_ext(site.source, next_ip, site.opcode_debit)?;
        match outcome {
            NativeCallExtDispatchOutcome::Completed {
                next_ip: completed_ip,
            } if completed_ip == next_ip => {
                let _ = self.current_poll_state()?;
                self.steps = steps;
                self.publish_slot_steps(steps);
                Ok(NativeCounterLoopStep::Continue)
            }
            NativeCallExtDispatchOutcome::Completed { .. } => {
                self.publish_slot_steps(steps);
                self.seat(NativeCounterLoopResult::BeforeInstructionDeopt);
                Ok(NativeCounterLoopStep::BeforeInstructionDeopt)
            }
            NativeCallExtDispatchOutcome::Handoff { pending } => {
                self.publish_slot_steps(steps);
                self.seat(NativeCounterLoopResult::AfterEffectHandoff { pending });
                Ok(NativeCounterLoopStep::AfterEffectHandoff)
            }
            NativeCallExtDispatchOutcome::Pending(error) => {
                self.publish_slot_steps(steps);
                self.seat(NativeCounterLoopResult::Pending(error));
                Ok(NativeCounterLoopStep::Pending)
            }
        }
    }

    /// Handle initial allocation, an exact source stop, or canonical base exit.
    pub fn boundary(
        &mut self,
        ordinal: u32,
        mode: NativeCounterLoopBoundaryMode,
        small_counter: i64,
        fcalls: i32,
        steps: u32,
        young_pressure: u32,
    ) -> Result<NativeCounterLoopStep, NativeLocalCallEntryRefusal> {
        let Some(site) = self.loan.plan.sites().get(ordinal as usize).copied() else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        match mode {
            NativeCounterLoopBoundaryMode::EntryAllocate => {
                if site.role != CounterLoopRole::Allocate || self.allocation_succeeded {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                self.materialize_paid_source(&site, small_counter, fcalls, steps)?;
                if self.budget_fired(fcalls, steps, young_pressure) {
                    self.publish_slot_steps(steps.saturating_sub(1));
                    self.seat(NativeCounterLoopResult::BudgetBeforeInstruction);
                    return Ok(NativeCounterLoopStep::Budget);
                }
                let observed = self.observed_code_epoch()?;
                if self.epoch.load(Ordering::Acquire) != observed {
                    self.publish_slot_steps(steps.saturating_sub(1));
                    self.seat(NativeCounterLoopResult::CodeEpochBeforeInstruction);
                    return Ok(NativeCounterLoopStep::CodeEpoch);
                }
                let next_ip = site
                    .source
                    .offset
                    .index()
                    .checked_add(1)
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let outcome = self.loan.original.dispatch_term_operation(
                    site.source,
                    site.opcode_debit,
                    dreamvm_native_statepoint::TermControlOperation::Allocate,
                    None,
                    None,
                )?;
                match outcome {
                    NativeTermOperationDispatchOutcome::Completed {
                        next_ip: completed_ip,
                    } if completed_ip == next_ip => {
                        self.allocation_succeeded = true;
                        self.steps = steps;
                        self.publish_slot_steps(steps);
                        Ok(NativeCounterLoopStep::Continue)
                    }
                    NativeTermOperationDispatchOutcome::Completed { .. } => {
                        self.publish_slot_steps(steps);
                        self.seat(NativeCounterLoopResult::BeforeInstructionDeopt);
                        Ok(NativeCounterLoopStep::BeforeInstructionDeopt)
                    }
                    NativeTermOperationDispatchOutcome::Handoff { pending } => {
                        self.publish_slot_steps(steps);
                        self.seat(NativeCounterLoopResult::AfterEffectHandoff { pending });
                        Ok(NativeCounterLoopStep::AfterEffectHandoff)
                    }
                    NativeTermOperationDispatchOutcome::Pending(error) => {
                        self.publish_slot_steps(steps);
                        self.seat(NativeCounterLoopResult::Pending(error));
                        Ok(NativeCounterLoopStep::Pending)
                    }
                    NativeTermOperationDispatchOutcome::Declined => {
                        self.publish_slot_steps(steps.saturating_sub(1));
                        self.seat(NativeCounterLoopResult::BeforeInstructionDeopt);
                        Ok(NativeCounterLoopStep::BeforeInstructionDeopt)
                    }
                }
            }
            NativeCounterLoopBoundaryMode::StopBeforeSource => {
                if !self.allocation_succeeded {
                    match site.role {
                        CounterLoopRole::Marker | CounterLoopRole::EntryGuard => {
                            // No canonical source state has changed yet. Let
                            // ordinary dispatch replay the complete entry from
                            // its original IP, with no generated receipt.
                            return Ok(NativeCounterLoopStep::Refused);
                        }
                        CounterLoopRole::Allocate => {}
                        _ => return Err(NativeLocalCallEntryRefusal::Publication),
                    }
                }
                if site.role == CounterLoopRole::BaseCaseResult {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                self.materialize_paid_source(&site, small_counter, fcalls, steps)?;
                if self.budget_fired(fcalls, steps, young_pressure) {
                    self.publish_slot_steps(steps.saturating_sub(1));
                    self.seat(NativeCounterLoopResult::BudgetBeforeInstruction);
                    return Ok(NativeCounterLoopStep::Budget);
                }
                let observed = self.observed_code_epoch()?;
                if site.poll_before_operation && self.epoch.load(Ordering::Acquire) != observed {
                    self.publish_slot_steps(steps.saturating_sub(1));
                    self.seat(NativeCounterLoopResult::CodeEpochBeforeInstruction);
                    return Ok(NativeCounterLoopStep::CodeEpoch);
                }
                if site.role == CounterLoopRole::CallOnly
                    && self.trace_generation.load(Ordering::Acquire)
                        != self.captured_trace_generation
                {
                    self.publish_slot_steps(steps.saturating_sub(1));
                    self.seat(NativeCounterLoopResult::TraceGenerationBeforeInstruction);
                    return Ok(NativeCounterLoopStep::TraceGeneration);
                }
                self.publish_slot_steps(steps.saturating_sub(1));
                self.seat(NativeCounterLoopResult::BeforeInstructionDeopt);
                Ok(NativeCounterLoopStep::BeforeInstructionDeopt)
            }
            NativeCounterLoopBoundaryMode::CanonicalBase => {
                if site.role != CounterLoopRole::BaseCaseResult || small_counter != 0 {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                self.materialize_unpaid_base(&site, small_counter, fcalls, steps)?;
                self.publish_slot_steps(steps);
                Ok(NativeCounterLoopStep::Continue)
            }
        }
    }

    /// Transfer the original result only after the native body has returned.
    pub fn take_output(&mut self) -> Option<NativeCounterLoopInvocationEscape> {
        (self.escape.output.is_some() || self.escape.panic.is_some())
            .then(|| core::mem::take(&mut self.escape))
    }

    /// Retain a caught framework panic until the original dispatcher is restored.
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

    /// Read canonical poll values after a same-owner dispatcher completion.
    pub fn current_poll_shadows(&mut self) -> Result<(i32, u32), NativeLocalCallEntryRefusal> {
        self.current_poll_state()
    }

    fn qualified_site(
        &mut self,
        ordinal: u32,
        role: CounterLoopRole,
    ) -> Result<CounterLoopSite, NativeLocalCallEntryRefusal> {
        let site = self
            .loan
            .plan
            .sites()
            .get(ordinal as usize)
            .copied()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let instruction = self
            .loan
            .binding
            .resolve_instruction(site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let same_owner = self
            .loan
            .original
            .with_process_state(|process, request, published| {
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return false;
                };
                !*published
                    && state.entry_mode == NativeLocalCallEntryMode::CounterLoop
                    && state.generation == request.generation
                    && Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    && state.source.function == site.source.function
            })?;
        if site.role != role
            || !same_owner
            || site.opcode_debit != P::CostModel::cost(instruction)
            || !site.poll_before_operation
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(site)
    }

    fn materialize_paid_source(
        &mut self,
        site: &CounterLoopSite,
        small_counter: i64,
        fcalls: i32,
        steps: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if !self.allocation_succeeded && site.role != CounterLoopRole::Allocate {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        self.materialize_source(site, small_counter, fcalls, steps, true)
    }

    fn materialize_unpaid_base(
        &mut self,
        site: &CounterLoopSite,
        small_counter: i64,
        fcalls: i32,
        steps: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        self.materialize_source(site, small_counter, fcalls, steps, false)
    }

    fn materialize_source(
        &mut self,
        site: &CounterLoopSite,
        small_counter: i64,
        fcalls: i32,
        steps: u32,
        paid: bool,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let plan = self.loan.plan;
        let reference_slot_written = self.reference_slot_written;
        let allocation_succeeded = self.allocation_succeeded;
        let initial_gc_live_hint = self.initial_gc_live_hint;
        let current_ordinal = plan
            .sites()
            .iter()
            .position(|candidate| candidate.source == site.source)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let role_ordinal = |role| {
            plan.sites()
                .iter()
                .position(|candidate| candidate.role == role)
                .ok_or(NativeLocalCallEntryRefusal::Publication)
        };
        let save_counter_ordinal = role_ordinal(CounterLoopRole::SaveCounter)?;
        let save_reference_ordinal = role_ordinal(CounterLoopRole::SaveReference)?;
        let set_index_ordinal = role_ordinal(CounterLoopRole::SetIndex)?;
        let set_delta_ordinal = role_ordinal(CounterLoopRole::SetDelta)?;
        let decrement_ordinal = role_ordinal(CounterLoopRole::Decrement)?;
        let restore_ordinal = role_ordinal(CounterLoopRole::RestoreReference)?;
        let saved_counter = current_ordinal > save_counter_ordinal;
        let saved_reference = current_ordinal > save_reference_ordinal;
        let decrement_completed = current_ordinal > decrement_ordinal;
        let after_restore =
            current_ordinal > restore_ordinal || site.role == CounterLoopRole::BaseCaseResult;
        let counter_was_decremented = self
            .initial_counter
            .is_some_and(|initial| small_counter < initial);
        let gc_live_hint = site.gc_live_hint_before.or_else(|| {
            if counter_was_decremented {
                Some(0)
            } else {
                initial_gc_live_hint
            }
        });
        self.loan.original.with_term_context(|process, terms| {
            let state = process
                .native_local_call
                .active
                .as_ref()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            let (base_y, base_words, base_calls, observed) = (
                state.base_y,
                state.base_words,
                state.base_calls,
                state.observed,
            );
            if process.call_stack.len() != base_calls {
                return Err(NativeLocalCallEntryRefusal::Stale);
            }
            let reference = if reference_slot_written {
                process
                    .y_stack
                    .get(base_y.saturating_add(1))
                    .copied()
                    .or_else(|| process.x_regs.first().copied())
                    .ok_or(NativeLocalCallEntryRefusal::Slot)?
            } else {
                process
                    .x_regs
                    .first()
                    .copied()
                    .ok_or(NativeLocalCallEntryRefusal::Slot)?
            };
            let has_frame = matches!(site.frame, dreamvm_ir::FrameState::Open { slots: 2 });
            if has_frame {
                let end = base_y
                    .checked_add(2)
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
                if process.y_stack.len() < end {
                    return Err(NativeLocalCallEntryRefusal::Allocation);
                }
                process.y_top = end;
                process.restore_stack_words(base_words.saturating_add(3));
                process.y_stack[base_y] = if saved_counter {
                    let value = if decrement_completed {
                        small_counter
                            .checked_add(1)
                            .ok_or(NativeLocalCallEntryRefusal::Publication)?
                    } else {
                        small_counter
                    };
                    terms
                        .small_word(value)
                        .map_err(|_| NativeLocalCallEntryRefusal::Slot)?
                } else {
                    process.nil_word
                };
                if saved_reference {
                    process.y_stack[base_y + 1] = reference;
                } else {
                    process.y_stack[base_y + 1] = process.nil_word;
                }
            } else {
                process.y_top = base_y;
                process.restore_stack_words(base_words);
            }
            if after_restore || site.role == CounterLoopRole::CallExt {
                if process.x_regs.is_empty() {
                    return Err(NativeLocalCallEntryRefusal::Slot);
                }
                process.x_regs[0] = reference;
            }
            let small = |value| {
                terms
                    .small_word(value)
                    .map_err(|_| NativeLocalCallEntryRefusal::Slot)
            };
            if current_ordinal > set_index_ordinal
                && current_ordinal <= decrement_ordinal
                && process.x_regs.len() > 1
            {
                process.x_regs[1] = small(1)?;
            } else if process.x_regs.len() > 1 {
                process.x_regs[1] = small(small_counter)?;
            }
            if current_ordinal > set_delta_ordinal && process.x_regs.len() > 2 {
                process.x_regs[2] = small(1)?;
            }
            if site.role == CounterLoopRole::CallExt {
                if process.x_regs.len() < 3 {
                    return Err(NativeLocalCallEntryRefusal::Slot);
                }
                process.x_regs[0] = reference;
                process.x_regs[1] = small(1)?;
                process.x_regs[2] = small(1)?;
            }
            if site.role == CounterLoopRole::BaseCaseResult {
                if process.x_regs.len() < 2 {
                    return Err(NativeLocalCallEntryRefusal::Slot);
                }
                process.x_regs[0] = reference;
                process.x_regs[1] = small(0)?;
            }
            if !has_frame && allocation_succeeded {
                let end = base_y
                    .checked_add(2)
                    .ok_or(NativeLocalCallEntryRefusal::Allocation)?;
                if let Some(slots) = process.y_stack.get_mut(base_y..end) {
                    for slot in slots {
                        *slot = process.nil_word;
                    }
                }
            }
            process.ip = site.source.offset.index();
            process.fcalls = fcalls;
            process.gc_live_hint = gc_live_hint;
            let state = process
                .native_local_call
                .active
                .as_mut()
                .ok_or(NativeLocalCallEntryRefusal::Stale)?;
            state.source = site.source;
            state.resume = site.source.offset.index() as u64 + 1;
            state.paid = paid.then_some(site.opcode_debit);
            state.observed = observed;
            Ok(())
        })??;
        self.steps = steps;
        self.reference_slot_written |= saved_reference || site.role == CounterLoopRole::CallExt;
        Ok(())
    }

    fn current_poll_state(&mut self) -> Result<(i32, u32), NativeLocalCallEntryRefusal> {
        self.loan.original.with_process(|process| {
            process
                .native_local_call
                .active
                .as_ref()
                .filter(|state| state.entry_mode == NativeLocalCallEntryMode::CounterLoop)
                .map(|_| {
                    (
                        process.fcalls,
                        u32::from(dreamvm_gc::young_alloc_pressure()),
                    )
                })
                .ok_or(NativeLocalCallEntryRefusal::Stale)
        })?
    }

    /// Read the code epoch observed by the original entry instruction.
    ///
    /// The generated code keeps this observation fixed for its bounded run and
    /// compares the live process epoch before each source effect.
    pub fn observed_code_epoch(&mut self) -> Result<u64, NativeLocalCallEntryRefusal> {
        self.loan.original.with_process(|process| {
            process
                .native_local_call
                .active
                .as_ref()
                .filter(|state| state.entry_mode == NativeLocalCallEntryMode::CounterLoop)
                .map(|state| state.observed)
                .ok_or(NativeLocalCallEntryRefusal::Stale)
        })?
    }

    fn budget_fired(&self, fcalls: i32, steps: u32, young_pressure: u32) -> bool {
        P::ALLOW_PREEMPTION
            && (P::YieldStrategy::should_yield(fcalls)
                || steps >= SLOT_STEP_CAP
                || young_pressure != 0
                || dreamvm_gc::young_alloc_pressure())
    }

    fn publish_slot_steps(&mut self, steps: u32) {
        self.loan.original.publish_slot_steps(steps);
    }

    fn seat(&mut self, result: NativeCounterLoopResult) {
        assert!(
            self.escape.output.is_none(),
            "counter-loop escape is one-shot"
        );
        self.escape.output = Some(result);
    }
}
