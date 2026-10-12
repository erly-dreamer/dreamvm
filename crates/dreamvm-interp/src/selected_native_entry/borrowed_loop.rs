//! Original-owner lender for a complete source-qualified borrowed loop.
//!
//! This module is available only to the owning default-off JIT feature. Its
//! receipts carry source, frame, reduction and capacity metadata, never term
//! words or addresses into the process register banks.

use super::*;
use dreamvm_ir::FrameState;
use dreamvm_native_statepoint::{
    BorrowedLoopOperation, BorrowedLoopPlan, BorrowedLoopRegisterState, BorrowedLoopTarget,
    BorrowedLoopValue,
};
use dreamvm_term::YoungAllocCapacityFacts;
#[cfg(feature = "test-observability")]
use std::cell::Cell;
use std::sync::atomic::{AtomicU64, Ordering};

/// Typed Small register shadows carried across the private borrowed-loop ABI.
///
/// Bit positions 0 through 15 name X0 through X15. Bits 16 and 17 name Y0 and
/// Y1. A clear bit means the value remains a canonical process root and is
/// obtained only inside the original-owner callback.
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NativeBorrowedLoopSmallState {
    /// Bit mask for the values in `values`.
    pub mask: u32,
    /// Signed Small values in X0..X15, Y0, Y1 order.
    pub values: [i64; 18],
}

/// Exact logical Y-frame state at one source boundary.
#[doc(hidden)]
pub type NativeBorrowedLoopFrame = FrameState;

/// Original Dispatcher state and pointer-free facts at loop entry or after an
/// original CallExt completion.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeBorrowedLoopEntryReceipt {
    /// Site ordinal in the exact borrowed-loop plan.
    pub source_ordinal: u32,
    /// Exact current source identity.
    pub source: InstructionSource,
    /// Debit already paid for the current source, if any.
    pub paid_debit: Option<u32>,
    /// Completed source steps before `source`.
    pub slot_steps: u32,
    /// Current original reduction counter.
    pub fcalls: i32,
    /// Small projection of the proved loop counter, if it is a Small.
    pub counter: Option<i64>,
    /// Small values already owned by generated SSA.
    pub small: NativeBorrowedLoopSmallState,
    /// Physical process Y watermark while the original owner is borrowed.
    pub physical_y_top: usize,
    /// Physical logical stack extent while the original owner is borrowed.
    pub physical_stack_words: usize,
    /// Original call's baseline Y watermark.
    pub base_y_top: usize,
    /// Original call's baseline logical stack extent.
    pub base_stack_words: usize,
    /// Source-derived logical frame at this boundary.
    pub logical_frame: NativeBorrowedLoopFrame,
    /// Latest original live-register hint, without consuming it.
    pub gc_live: Option<u16>,
    /// Exact raw inputs to the original young-capacity check.
    pub capacity: YoungAllocCapacityFacts,
    /// Whether both the Dispatcher and policy permit a scheduler yield.
    pub yield_enabled: bool,
    /// Epoch captured when the accepted native call was created.
    pub observed_code_epoch: u64,
    /// Current code epoch, loaded with Acquire ordering.
    pub code_epoch: u64,
    /// Trace-pattern generation captured at accepted native call creation.
    pub observed_trace_pattern_generation: u64,
    /// Current trace-pattern generation, loaded with Acquire ordering.
    pub trace_pattern_generation: u64,
}

/// Exact current source receipt from the sealed producer.
#[doc(hidden)]
#[derive(Debug, Clone, Copy)]
pub struct NativeBorrowedLoopSourceReceipt {
    /// Site ordinal in the exact borrowed-loop plan.
    pub source_ordinal: u32,
    /// Exact source identity named by that site.
    pub source: InstructionSource,
    /// Debit already applied before the generated pre-operation poll.
    pub paid_debit: Option<u32>,
    /// Completed sources before the current source.
    pub slot_steps_before: u32,
    /// Completed sources if this generated source operation completes.
    pub slot_steps_after: u32,
    /// Original reduction counter after the source debit.
    pub fcalls: i32,
    /// Current Small loop counter when present.
    pub counter: Option<i64>,
    /// Small values owned by generated SSA at this source boundary.
    pub small: NativeBorrowedLoopSmallState,
    /// Logical frame proven at this source boundary.
    pub logical_frame: NativeBorrowedLoopFrame,
    /// Latest source live-register hint, if one has been observed.
    pub gc_live: Option<u16>,
    /// Whether preemption is permitted by the original Dispatcher and policy.
    pub yield_enabled: bool,
    /// Pressure observed at the latest original-owner boundary.
    pub young_pressure: bool,
}

/// Test-only stage reached by the most recent borrowed-loop CallExt boundary.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NativeBorrowedLoopCallExtStage {
    /// Validate the exact original owner cursor.
    OwnerCursor = 1,
    /// Validate source ordinal, debit, and slot-step receipt.
    SourceReceipt = 2,
    /// Validate the CallExt plan shape and exact successor.
    SourceShape = 3,
    /// Validate the source receipt's poll fields.
    PollReceipt = 4,
    /// Check whether the original poll would yield before the CallExt.
    PollWouldYield = 5,
    /// Validate the original bytecode instruction and MFA.
    BytecodeInstruction = 6,
    /// Materialize canonical roots and frame before the effect.
    MaterializeRoots = 7,
    /// Publish the exact paid source before original dispatch.
    PublishSource = 8,
    /// Dispatch the canonical CallExt through the original owner.
    Dispatch = 9,
    /// Validate and capture the exact post-effect successor.
    SuccessorReceipt = 10,
    /// The effect and successor receipt both completed.
    Complete = 11,
}

/// Test-only substage reached while materializing roots for CallExt.
#[cfg(feature = "test-observability")]
#[doc(hidden)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum NativeBorrowedLoopMaterializeStage {
    /// Check the logical frame against the admitted shape.
    FrameAdmission = 1,
    /// Validate the retained physical frame geometry.
    PhysicalFrameGeometry = 2,
    /// Resolve one target X or Y register from its symbolic role.
    TargetRoleResolution = 3,
    /// Record the live-register hint before changing the frame.
    LiveRegisterHint = 4,
    /// Apply the exact logical frame transition to the original process.
    FrameTransition = 5,
    /// Write the staged canonical X and Y roots.
    CanonicalRootWrites = 6,
    /// Root and frame materialization completed.
    Complete = 7,
}

/// Exact uncommon stop observed by the generated loop.
#[doc(hidden)]
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NativeBorrowedLoopExit {
    /// Leave before the source operation and let the original Dispatcher run it.
    Deopt = 0,
    /// Leave through the original Dispatcher budget and pressure path.
    Budget = 1,
    /// Leave after the source epoch poll changed.
    Epoch = 2,
    /// Original capacity request refused the taken Allocate edge.
    AllocationRefused = 3,
    /// Trace-pattern generation changed before a elided source event.
    TraceChanged = 4,
}

/// Result of one original-owner boundary.
#[doc(hidden)]
#[allow(
    clippy::large_enum_variant,
    reason = "pending keeps the exact original move-only interpreter outcome"
)]
pub enum NativeBorrowedLoopStep {
    /// Original CallExt completed with the exact expected owner and successor.
    Continue {
        /// Exact next source ordinal for generated execution.
        successor_ordinal: u32,
        /// Refreshed original-owner state after canonical postlude completion.
        receipt: NativeBorrowedLoopEntryReceipt,
    },
    /// Retire generated execution at an exact current source boundary.
    Retire(NativeBorrowedLoopExit),
    /// Preserve a pending or terminal result from original dispatch.
    Pending(InterpError),
    /// A canonical effect completed, and the original dispatcher must settle
    /// its handoff before any generated source can run again.
    AfterEffectHandoff,
    /// The original continuation no longer satisfies the sealed receipt.
    ProtocolFailure,
}

/// Move-only result retained while a generated callback crosses its C ABI.
#[doc(hidden)]
pub enum NativeBorrowedLoopInvocationOutput {
    /// Exact pending interpreter result from the original dispatcher.
    Pending(InterpError),
    /// Framework panic caught before it could cross the generated ABI.
    FrameworkPanic(Box<dyn core::any::Any + Send>),
}

/// One invocation under the exact original Dispatcher, process and term owner.
///
/// The scope borrows the Dispatcher loan; it creates no replacement owner and
/// never stores a term word. Canonical roots and frame slots are materialized
/// only at CallExt or a terminal source boundary.
#[doc(hidden)]
pub struct NativeBorrowedLoopInvocationScope<
    'scope,
    'loan,
    'dispatch,
    'heap,
    'plan,
    P: SchedulingPolicy,
> {
    original: &'scope mut NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>,
    plan: &'plan BorrowedLoopPlan,
    code_epoch: &'scope AtomicU64,
    trace_pattern_generation: &'scope AtomicU64,
    observed_code_epoch: u64,
    observed_trace_pattern_generation: u64,
    /// Last source published by the canonical owner while this cursor runs.
    owner_source: InstructionSource,
    /// Symbolic roles occupying canonical roots at the most recent boundary.
    /// This is alias bookkeeping only and never retains term words.
    materialized_roles: [BorrowedLoopValue; 18],
    /// Current logical function arguments, represented only by plan roles.
    argument_bindings: [BorrowedLoopValue; 16],
    /// A completed effect is followed by a sealed backedge unless execution
    /// retires in the post-effect suffix. Apply its transfer at the first
    /// pre-effect boundary of the next iteration.
    backedge_transfer_pending: bool,
    /// Number of this invocation's Y slots that are physically open.
    /// A zero logical frame may retain the slots only between private loop
    /// sources; every effect or exit materializes and closes that tail.
    physical_y_slots: u16,
    /// Exact move-only result escrowed by a generated callback.
    output: Option<NativeBorrowedLoopInvocationOutput>,
    /// Diagnostic-only CallExt stage, absent from ordinary runtime builds.
    #[cfg(feature = "test-observability")]
    last_call_ext_stage: Option<NativeBorrowedLoopCallExtStage>,
    /// Last nested root-materialization check, including its typed target.
    #[cfg(feature = "test-observability")]
    last_call_ext_materialize_detail: Option<(
        NativeBorrowedLoopMaterializeStage,
        Option<u8>,
        Option<BorrowedLoopValue>,
    )>,
}

impl<'loan, 'dispatch, 'heap, P: SchedulingPolicy>
    NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>
{
    /// Borrow the sealed plan under this exact accepted Dispatcher owner.
    ///
    /// # Errors
    /// Refuses a foreign plan, stale source, missing slot context, or unrelated
    /// code or trace generation before generated execution can begin.
    pub fn with_borrowed_loop_plan<'plan, R>(
        &mut self,
        plan: &'plan BorrowedLoopPlan,
        code_epoch: &AtomicU64,
        trace_pattern_generation: &AtomicU64,
        callback: impl for<'scope> FnOnce(
            &mut NativeBorrowedLoopInvocationScope<'scope, 'loan, 'dispatch, 'heap, 'plan, P>,
        ) -> R,
    ) -> Result<R, NativeLocalCallEntryRefusal> {
        let mut scope = NativeBorrowedLoopInvocationScope::new(
            self,
            plan,
            code_epoch,
            trace_pattern_generation,
        )?;
        Ok(callback(&mut scope))
    }
}

impl<'scope, 'loan, 'dispatch, 'heap, 'plan, P: SchedulingPolicy>
    NativeBorrowedLoopInvocationScope<'scope, 'loan, 'dispatch, 'heap, 'plan, P>
{
    fn new(
        original: &'scope mut NativeLocalCallContextLoan<'loan, 'dispatch, 'heap, P>,
        plan: &'plan BorrowedLoopPlan,
        code_epoch: &'scope AtomicU64,
        trace_pattern_generation: &'scope AtomicU64,
    ) -> Result<Self, NativeLocalCallEntryRefusal> {
        let (observed_code_epoch, observed_trace_pattern_generation, physical_y_slots) = original
            .with_parts(|process, context, request, published| {
                let Some(site) = plan.sites().get(plan.entry() as usize) else {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                };
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                let Some(registries) = context.vm_registries else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                let bound = plan.execution().bind(request.owner.module()).is_ok();
                if *published
                    || !bound
                    || request.entry_mode != NativeLocalCallEntryMode::BorrowedLoop
                    || request.return_resume
                    || request.entry_ip != site.source.offset.index()
                    || process.ip != site.source.offset.index()
                    || state.entry_mode != NativeLocalCallEntryMode::BorrowedLoop
                    || state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source != site.source
                    || state.paid.is_some()
                    || state.source.function != plan.execution().source
                    || !core::ptr::eq(code_epoch, process.code_load_epoch().as_atomic())
                    || !core::ptr::eq(
                        trace_pattern_generation,
                        &registries.selected_trace_pattern_generation,
                    )
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let slots = match site.pre_frame {
                    FrameState::NoFrame => 0,
                    FrameState::Open { slots } => slots,
                };
                let expected_y = state
                    .base_y
                    .checked_add(usize::from(slots))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let expected_words = state
                    .base_words
                    .checked_add(usize::from(slots))
                    .and_then(|words| words.checked_add(if slots == 0 { 0 } else { 1 }))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                if process.y_top != expected_y || process.stack_words != expected_words {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                Ok((
                    state.observed,
                    state.observed_trace_pattern_generation,
                    slots,
                ))
            })??;
        let entry_site = plan
            .sites()
            .get(plan.entry() as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let mut argument_bindings = [BorrowedLoopValue::Unknown; 16];
        if plan.shape().arity > argument_bindings.len() as u32 {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        for (index, binding) in argument_bindings
            .iter_mut()
            .enumerate()
            .take(plan.shape().arity as usize)
        {
            *binding = plan
                .entry_argument_role(index as u16)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        }
        Ok(Self {
            original,
            plan,
            code_epoch,
            trace_pattern_generation,
            observed_code_epoch,
            observed_trace_pattern_generation,
            owner_source: entry_site.source,
            // Keep the source plan's role labels verbatim. In particular,
            // `EffectResult` and `LoopCarriedArgument(i)` can occupy
            // different physical roots at the same boundary. The separate
            // argument binding vector resolves a requested carried argument
            // without collapsing those physical generations.
            materialized_roles: register_roles(entry_site.registers_before),
            argument_bindings,
            backedge_transfer_pending: false,
            physical_y_slots,
            output: None,
            #[cfg(feature = "test-observability")]
            last_call_ext_stage: None,
            #[cfg(feature = "test-observability")]
            last_call_ext_materialize_detail: None,
        })
    }

    /// Observe whether a callback is bound to the exact plan allocation.
    #[must_use]
    pub fn matches_borrowed_loop_plan(&self, plan: &BorrowedLoopPlan) -> bool {
        core::ptr::eq(self.plan, plan)
    }

    /// Return the last diagnostic stage for a CallExt refusal.
    #[cfg(feature = "test-observability")]
    #[must_use]
    pub fn last_call_ext_stage(&self) -> Option<NativeBorrowedLoopCallExtStage> {
        self.last_call_ext_stage
    }

    /// Return the nested root-materialization diagnostic for the last CallExt.
    #[cfg(feature = "test-observability")]
    #[must_use]
    pub fn last_call_ext_materialize_detail(
        &self,
    ) -> Option<(
        NativeBorrowedLoopMaterializeStage,
        Option<u8>,
        Option<BorrowedLoopValue>,
    )> {
        self.last_call_ext_materialize_detail
    }

    /// Capture exact original entry state before generated instructions run.
    ///
    /// The counter is projected once through the current process term owner.
    /// A non-Small counter remains `None` so generated code can take the exact
    /// source guard or retire to ordinary dispatch.
    pub fn loop_entry_receipt(
        &mut self,
    ) -> Result<NativeBorrowedLoopEntryReceipt, NativeLocalCallEntryRefusal> {
        let site = *self
            .plan
            .sites()
            .get(self.plan.entry() as usize)
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let count_register = Register::X(self.plan.shape().count_argument);
        if site.registers_before.value(count_register) != BorrowedLoopValue::Counter {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let count_argument = usize::from(self.plan.shape().count_argument);
        let slot_steps = self.original.dispatcher.slot_steps;
        if slot_steps != self.original.request.slot_steps {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let yield_enabled = self.original.dispatcher.preemptible && P::ALLOW_PREEMPTION;
        let captured = self.original.with_term_context(|process, terms| {
            let Some(state) = process.native_local_call.active.as_ref() else {
                return Err(NativeLocalCallEntryRefusal::Stale);
            };
            let word = process
                .x_regs
                .get(count_argument)
                .copied()
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            let counter = terms
                .owner_lexical_small(word)
                .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
            let mut small = NativeBorrowedLoopSmallState::default();
            if let Some(value) = counter {
                if count_argument >= 16 {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                small.mask |= 1 << count_argument;
                small.values[count_argument] = value;
            }
            Ok((
                state.base_y,
                state.base_words,
                state.observed,
                state.observed_trace_pattern_generation,
                process.ip,
                process.y_top,
                process.stack_words,
                process.fcalls,
                process.gc_live_hint,
                state.paid,
                counter,
                small,
            ))
        })??;
        let (
            base_y_top,
            base_stack_words,
            observed_code_epoch,
            observed_trace_pattern_generation,
            ip,
            physical_y_top,
            physical_stack_words,
            fcalls,
            gc_live,
            paid,
            counter,
            small,
        ) = captured;
        if ip != site.source.offset.index()
            || observed_code_epoch != self.observed_code_epoch
            || observed_trace_pattern_generation != self.observed_trace_pattern_generation
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(NativeBorrowedLoopEntryReceipt {
            source_ordinal: site.ordinal,
            source: site.source,
            paid_debit: paid,
            slot_steps,
            fcalls,
            counter,
            small,
            physical_y_top,
            physical_stack_words,
            base_y_top,
            base_stack_words,
            logical_frame: site.pre_frame,
            gc_live,
            capacity: dreamvm_gc::young_alloc_capacity_facts(),
            yield_enabled,
            observed_code_epoch,
            code_epoch: self.code_epoch.load(Ordering::Acquire),
            observed_trace_pattern_generation,
            trace_pattern_generation: self.trace_pattern_generation.load(Ordering::Acquire),
        })
    }

    /// Dispatch the exact effect source through the original Dispatcher.
    pub fn call_ext(
        &mut self,
        receipt: NativeBorrowedLoopSourceReceipt,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::OwnerCursor);
            self.last_call_ext_materialize_detail = None;
        }
        self.validate_owner_cursor()?;

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::SourceReceipt);
        }
        let site = self.validate_source_receipt(receipt)?;

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::SourceShape);
        }
        let BorrowedLoopOperation::CallExt {
            arity,
            module,
            function,
        } = site.operation
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if site.ordinal != self.plan.shape().effect_call
            || site.pre_frame != receipt.logical_frame
            || receipt.paid_debit != Some(site.opcode_debit)
            || receipt.slot_steps_after
                != receipt
                    .slot_steps_before
                    .saturating_add(site.slot_step_cost)
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let Some(BorrowedLoopTarget::Site(successor_ordinal)) = site.success else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if successor_ordinal != site.ordinal.saturating_add(1) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let successor = self
            .plan
            .sites()
            .get(successor_ordinal as usize)
            .copied()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let expected_live = match self
            .plan
            .sites()
            .get(self.plan.shape().allocate as usize)
            .map(|site| site.operation)
        {
            Some(BorrowedLoopOperation::Allocate { live, .. }) => live,
            _ => return Err(NativeLocalCallEntryRefusal::Publication),
        };
        if receipt.gc_live != Some(expected_live)
            || successor.source.function != site.source.function
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::PollReceipt);
        }
        self.validate_poll_receipt(receipt)?;

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::PollWouldYield);
        }
        if self.source_poll_would_yield(receipt) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::BytecodeInstruction);
        }
        let request = self.original.request;
        let source_module = request.owner.module();
        let Some(Instruction::CallExt {
            arity: source_arity,
            dest,
        }) = source_module.instructions.get(site.source.offset.index())
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if *source_arity != arity
            || dest.arity != arity
            || dest.module != module
            || dest.function != function
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        self.prepare_loop_arguments_for_source(site.ordinal)?;

        // The generated source polls before this callback. Recheck both
        // independently published generations at the owner boundary to close
        // the race between that poll and the canonical effect.
        if self.code_epoch.load(Ordering::Acquire) != self.observed_code_epoch {
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::MaterializeRoots);
            }
            self.materialize_source_roots(site, receipt, arity, Some(expected_live))?;
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::PublishSource);
            }
            self.publish_current_source(receipt)?;
            return Ok(NativeBorrowedLoopStep::Retire(
                NativeBorrowedLoopExit::Epoch,
            ));
        }
        if self.trace_pattern_generation.load(Ordering::Acquire)
            != self.observed_trace_pattern_generation
        {
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::MaterializeRoots);
            }
            self.materialize_source_roots(site, receipt, arity, Some(expected_live))?;
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::PublishSource);
            }
            self.publish_current_source(receipt)?;
            return Ok(NativeBorrowedLoopStep::Retire(
                NativeBorrowedLoopExit::TraceChanged,
            ));
        }

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::MaterializeRoots);
        }
        self.materialize_source_roots(site, receipt, arity, Some(expected_live))?;
        let success_ip = successor.source.offset.index();

        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::PublishSource);
        }
        self.publish_current_source(receipt)?;
        // The canonical CallExt is dispatched as the already-attempted
        // source. Preserve its post-attempt step receipt after publishing the
        // current source's pre-attempt cursor coordinate.
        self.original.dispatcher.slot_steps = receipt.slot_steps_after;
        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::Dispatch);
        }
        match self
            .original
            .dispatch_call_ext(site.source, success_ip, site.opcode_debit)
        {
            Ok(NativeCallExtDispatchOutcome::Completed { next_ip }) if next_ip == success_ip => {
                self.original
                    .with_process_state(|process, request, published| {
                        if *published {
                            return Err(NativeLocalCallEntryRefusal::Stale);
                        }
                        let Some(state) = process.native_local_call.active.as_mut() else {
                            return Err(NativeLocalCallEntryRefusal::Stale);
                        };
                        if state.generation != request.generation
                            || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                            || state.paid.is_some()
                        {
                            return Err(NativeLocalCallEntryRefusal::Stale);
                        }
                        state.source = successor.source;
                        state.resume = success_ip as u64 + 1;
                        Ok(())
                    })??;
                self.owner_source = successor.source;

                // `successor.registers_before` is the sealed post-CallExt role
                // map. It excludes the source's pre-effect X0 value, which
                // the canonical CallExt has overwritten with its result, while
                // preserving any duplicate alias still rooted in another X/Y.
                self.materialized_roles = register_roles(successor.registers_before);
                let mut small = receipt.small;
                small.mask &= !1;
                small.values[0] = 0;
                #[cfg(feature = "test-observability")]
                {
                    self.last_call_ext_stage =
                        Some(NativeBorrowedLoopCallExtStage::SuccessorReceipt);
                }
                let successor_receipt = self.snapshot_successor_receipt(
                    successor,
                    receipt.counter,
                    small,
                    receipt.slot_steps_after,
                    receipt.gc_live,
                )?;
                self.backedge_transfer_pending = true;
                #[cfg(feature = "test-observability")]
                {
                    self.last_call_ext_stage = Some(NativeBorrowedLoopCallExtStage::Complete);
                }
                Ok(NativeBorrowedLoopStep::Continue {
                    successor_ordinal,
                    receipt: successor_receipt,
                })
            }
            Ok(NativeCallExtDispatchOutcome::Completed { .. }) => {
                Ok(NativeBorrowedLoopStep::ProtocolFailure)
            }
            Ok(NativeCallExtDispatchOutcome::Handoff {
                pending: Some(error),
            })
            | Ok(NativeCallExtDispatchOutcome::Pending(error)) => {
                Ok(NativeBorrowedLoopStep::Pending(error))
            }
            Ok(NativeCallExtDispatchOutcome::Handoff { pending: None }) => {
                Ok(NativeBorrowedLoopStep::AfterEffectHandoff)
            }
            Err(_) => {
                // The canonical helper declined before entering the effect.
                // Replay this exact source under the original Dispatcher with
                // the debit receipt still attached to it.
                self.original.dispatcher.slot_steps = receipt.slot_steps_before;
                Ok(NativeBorrowedLoopStep::Retire(
                    NativeBorrowedLoopExit::Deopt,
                ))
            }
        }
    }

    fn validate_source_receipt(
        &self,
        receipt: NativeBorrowedLoopSourceReceipt,
    ) -> Result<dreamvm_native_statepoint::BorrowedLoopSite, NativeLocalCallEntryRefusal> {
        let site = self
            .plan
            .sites()
            .get(receipt.source_ordinal as usize)
            .copied()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        let valid_paid = receipt
            .paid_debit
            .is_none_or(|debit| debit == site.opcode_debit);
        let expected_steps = if receipt.paid_debit.is_some() {
            receipt
                .slot_steps_before
                .saturating_add(site.slot_step_cost)
        } else {
            receipt.slot_steps_before
        };
        let valid_steps = receipt.slot_steps_after == expected_steps;
        if site.ordinal != receipt.source_ordinal
            || site.source != receipt.source
            || site.source.function != self.plan.execution().source
            || !valid_paid
            || !valid_steps
            || receipt.small.mask & !((1 << 18) - 1) != 0
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        Ok(site)
    }

    /// Publish the generated source receipt into the one original process and
    /// Dispatcher before ordinary instruction replay or budget settlement.
    fn publish_current_source(
        &mut self,
        receipt: NativeBorrowedLoopSourceReceipt,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let site = self.validate_source_receipt(receipt)?;
        self.validate_owner_cursor()?;
        self.original
            .with_process_state(|process, request, published| {
                if *published {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let Some(state) = process.native_local_call.active.as_mut() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                if state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.entry_mode != NativeLocalCallEntryMode::BorrowedLoop
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                state.source = site.source;
                state.resume = site.source.offset.index() as u64 + 1;
                state.paid = receipt.paid_debit;
                process.ip = site.source.offset.index();
                process.fcalls = receipt.fcalls;
                if let Some(live) = receipt.gc_live {
                    process.record_gc_live(u32::from(live));
                }
                Ok(())
            })??;
        self.original.dispatcher.slot_steps = receipt.slot_steps_before;
        self.owner_source = site.source;
        Ok(())
    }

    fn validate_owner_cursor(&mut self) -> Result<(), NativeLocalCallEntryRefusal> {
        let owner_source = self.owner_source;
        let expected_generation = self.original.request.generation;
        let expected_owner = Arc::clone(&self.original.request.owner.0);
        self.original
            .with_process_state(|process, request, published| {
                if *published {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                if request.generation != expected_generation
                    || !Arc::ptr_eq(&state.owner.0, &expected_owner)
                    || state.generation != expected_generation
                    || state.entry_mode != NativeLocalCallEntryMode::BorrowedLoop
                    || state.source != owner_source
                    || process.ip != owner_source.offset.index()
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                Ok(())
            })??;
        Ok(())
    }

    fn materialize_source_roots(
        &mut self,
        site: dreamvm_native_statepoint::BorrowedLoopSite,
        receipt: NativeBorrowedLoopSourceReceipt,
        arity: u32,
        gc_live: Option<u16>,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        #[cfg(feature = "test-observability")]
        let mut detail = (
            NativeBorrowedLoopMaterializeStage::FrameAdmission,
            None,
            None,
        );
        let slots = match receipt.logical_frame {
            FrameState::NoFrame => 0,
            FrameState::Open { slots } => slots,
        };
        if slots != 0 && (slots != self.plan.shape().frame_slots || slots > 2) {
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_materialize_detail = Some(detail);
            }
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let roles = self.materialized_roles;
        let argument_bindings = self.argument_bindings;
        let target = site.registers_before;
        let counter = receipt.counter;
        let small = receipt.small;
        let physical_y_slots = self.physical_y_slots;
        let plan = self.plan;
        if physical_y_slots != 0
            && slots == 0
            && !is_source_atomic_loop_tail_deallocation(self.original.request, plan)
        {
            #[cfg(feature = "test-observability")]
            {
                self.last_call_ext_materialize_detail = Some(detail);
            }
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        #[cfg(feature = "test-observability")]
        let detail_stage = Cell::new(NativeBorrowedLoopMaterializeStage::FrameAdmission);
        #[cfg(feature = "test-observability")]
        let detail_register = Cell::new(None::<u8>);
        #[cfg(feature = "test-observability")]
        let detail_role = Cell::new(None::<BorrowedLoopValue>);
        let materialized = self
            .original
            .with_parts(|process, context, request, published| {
                if *published {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let terms = context
                    .term_context
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                if !process.ensure_x(15) {
                    return Err(NativeLocalCallEntryRefusal::Allocation);
                }

                #[cfg(feature = "test-observability")]
                detail_stage.set(NativeBorrowedLoopMaterializeStage::PhysicalFrameGeometry);
                let state = process
                    .native_local_call
                    .active
                    .as_ref()
                    .ok_or(NativeLocalCallEntryRefusal::Stale)?;
                let base_y = state.base_y;
                let base_words = state.base_words;
                let base_top = base_y
                    .checked_add(usize::from(physical_y_slots))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let opened_words = base_words
                    .checked_add(usize::from(physical_y_slots))
                    .and_then(|words| words.checked_add(if physical_y_slots == 0 { 0 } else { 1 }))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let is_closed = process.y_top == base_y && process.stack_words == base_words;
                let is_open = process.y_top == base_top && process.stack_words == opened_words;
                if !is_closed && !is_open {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                if (physical_y_slots == 0) != is_closed {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }

                let mut staged = [process.nil_word; 18];
                for index in 0..18 {
                    let register = register_at(index);
                    let role = target.value(register);
                    #[cfg(feature = "test-observability")]
                    {
                        detail_stage.set(NativeBorrowedLoopMaterializeStage::TargetRoleResolution);
                        detail_register.set(Some(index as u8));
                        detail_role.set(Some(role));
                    }
                    if index < 16 {
                        if role == BorrowedLoopValue::Unknown {
                            if index < arity as usize {
                                return Err(NativeLocalCallEntryRefusal::Publication);
                            }
                            staged[index] = process.x_regs[index];
                        } else {
                            staged[index] = resolve_loop_role_word(
                                process,
                                terms,
                                request,
                                &roles,
                                physical_y_slots,
                                role,
                                index,
                                counter,
                                small,
                                &argument_bindings,
                            )?;
                        }
                    } else if index - 16 < usize::from(slots) {
                        if role == BorrowedLoopValue::Unknown {
                            return Err(NativeLocalCallEntryRefusal::Publication);
                        }
                        staged[index] = resolve_loop_role_word(
                            process,
                            terms,
                            request,
                            &roles,
                            physical_y_slots,
                            role,
                            index,
                            counter,
                            small,
                            &argument_bindings,
                        )?;
                    } else {
                        staged[index] = process.nil_word;
                    }
                }

                #[cfg(feature = "test-observability")]
                detail_stage.set(NativeBorrowedLoopMaterializeStage::LiveRegisterHint);
                if let Some(live) = gc_live {
                    process.record_gc_live(u32::from(live));
                }

                #[cfg(feature = "test-observability")]
                {
                    detail_stage.set(NativeBorrowedLoopMaterializeStage::FrameTransition);
                    detail_register.set(None);
                    detail_role.set(None);
                }
                match (physical_y_slots, slots) {
                    (0, 0) => {}
                    (0, open_slots) => process.open_y_frame(usize::from(open_slots)),
                    (open_slots, 0) => {
                        process.retire_atomic_tail_y_slots(usize::from(open_slots));
                        process.y_top = process.y_top.saturating_sub(usize::from(open_slots));
                        process.scrub_unrestorable_y_tail();
                        process.shrink_stack_words(usize::from(open_slots).saturating_add(1));
                    }
                    (open_slots, target_slots) if open_slots == target_slots => {}
                    _ => return Err(NativeLocalCallEntryRefusal::Stale),
                }
                #[cfg(feature = "test-observability")]
                detail_stage.set(NativeBorrowedLoopMaterializeStage::CanonicalRootWrites);
                for (index, word) in staged.iter().copied().take(16).enumerate() {
                    process.x_regs[index] = word;
                }
                for index in 0..usize::from(slots) {
                    process.y_stack[process.y_top - 1 - index] = staged[16 + index];
                }
                Ok(())
            });
        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_materialize_detail =
                Some((detail_stage.get(), detail_register.get(), detail_role.get()));
        }
        materialized??;
        #[cfg(feature = "test-observability")]
        {
            self.last_call_ext_materialize_detail =
                Some((NativeBorrowedLoopMaterializeStage::Complete, None, None));
        }
        self.physical_y_slots = slots;
        // Preserve each producer role as the identity of the word written to
        // that canonical root. Resolution of LoopCarriedArgument happens
        // only when a later source asks for that logical argument.
        let mut materialized_roles = register_roles(site.registers_before);
        for index in 0..16 {
            if target.value(Register::X(index as u16)) == BorrowedLoopValue::Unknown {
                materialized_roles[index] = roles[index];
            }
        }
        self.materialized_roles = materialized_roles;
        Ok(())
    }

    fn snapshot_successor_receipt(
        &mut self,
        successor: dreamvm_native_statepoint::BorrowedLoopSite,
        counter: Option<i64>,
        small: NativeBorrowedLoopSmallState,
        slot_steps: u32,
        gc_live: Option<u16>,
    ) -> Result<NativeBorrowedLoopEntryReceipt, NativeLocalCallEntryRefusal> {
        if self.original.dispatcher.slot_steps != slot_steps {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        let yield_enabled = self.original.dispatcher.preemptible && P::ALLOW_PREEMPTION;
        let physical_y_slots = self.physical_y_slots;
        let captured = self
            .original
            .with_process_state(|process, request, published| {
                if *published {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                if state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source != successor.source
                    || state.paid.is_some()
                    || process.ip != successor.source.offset.index()
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let expected_y = state
                    .base_y
                    .checked_add(usize::from(physical_y_slots))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                let expected_words = state
                    .base_words
                    .checked_add(usize::from(physical_y_slots))
                    .and_then(|words| words.checked_add(if physical_y_slots == 0 { 0 } else { 1 }))
                    .ok_or(NativeLocalCallEntryRefusal::Publication)?;
                if process.y_top != expected_y || process.stack_words != expected_words {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                Ok((
                    state.base_y,
                    state.base_words,
                    process.y_top,
                    process.stack_words,
                    process.fcalls,
                    process.gc_live_hint.or(gc_live),
                ))
            })??;
        Ok(NativeBorrowedLoopEntryReceipt {
            source_ordinal: successor.ordinal,
            source: successor.source,
            paid_debit: None,
            slot_steps,
            fcalls: captured.4,
            counter,
            small,
            physical_y_top: captured.2,
            physical_stack_words: captured.3,
            base_y_top: captured.0,
            base_stack_words: captured.1,
            logical_frame: successor.pre_frame,
            gc_live: captured.5,
            capacity: dreamvm_gc::young_alloc_capacity_facts(),
            yield_enabled,
            observed_code_epoch: self.observed_code_epoch,
            code_epoch: self.code_epoch.load(Ordering::Acquire),
            observed_trace_pattern_generation: self.observed_trace_pattern_generation,
            trace_pattern_generation: self.trace_pattern_generation.load(Ordering::Acquire),
        })
    }

    /// Preserve the original failed capacity request at one taken Allocate edge.
    pub fn allocation_refusal(
        &mut self,
        receipt: NativeBorrowedLoopSourceReceipt,
        slots: u16,
        live: u16,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        self.validate_owner_cursor()?;
        let site = self.validate_source_receipt(receipt)?;
        let BorrowedLoopOperation::Allocate {
            slots: planned_slots,
            live: planned_live,
        } = site.operation
        else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        let Some(BorrowedLoopTarget::Site(successor_ordinal)) = site.success else {
            return Err(NativeLocalCallEntryRefusal::Publication);
        };
        if site.ordinal != self.plan.shape().allocate
            || planned_slots != slots
            || planned_live != live
            || site.pre_frame != FrameState::NoFrame
            || receipt.logical_frame != site.pre_frame
            || receipt.paid_debit != Some(site.opcode_debit)
            || receipt.gc_live != Some(live)
            || receipt.slot_steps_after
                != receipt
                    .slot_steps_before
                    .saturating_add(site.slot_step_cost)
            || successor_ordinal != site.ordinal.saturating_add(1)
        {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        let successor = self
            .plan
            .sites()
            .get(successor_ordinal as usize)
            .copied()
            .ok_or(NativeLocalCallEntryRefusal::Publication)?;
        if successor.source.function != site.source.function {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        self.validate_poll_receipt(receipt)?;
        if self.source_poll_would_yield(receipt) {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        self.prepare_loop_arguments_for_source(site.ordinal)?;
        if self.code_epoch.load(Ordering::Acquire) != self.observed_code_epoch {
            let prior_live = self.original.with_process(|process| process.gc_live_hint)?;
            let exit_receipt = NativeBorrowedLoopSourceReceipt {
                gc_live: prior_live,
                ..receipt
            };
            self.materialize_source_roots(site, receipt, 0, None)?;
            self.publish_current_source(exit_receipt)?;
            return Ok(NativeBorrowedLoopStep::Retire(
                NativeBorrowedLoopExit::Epoch,
            ));
        }
        if self.trace_pattern_generation.load(Ordering::Acquire)
            != self.observed_trace_pattern_generation
        {
            let prior_live = self.original.with_process(|process| process.gc_live_hint)?;
            let exit_receipt = NativeBorrowedLoopSourceReceipt {
                gc_live: prior_live,
                ..receipt
            };
            self.materialize_source_roots(site, receipt, 0, None)?;
            self.publish_current_source(exit_receipt)?;
            return Ok(NativeBorrowedLoopStep::Retire(
                NativeBorrowedLoopExit::TraceChanged,
            ));
        }

        // A logical NoFrame interval may retain the previous physical tail.
        // Materialization closes it before the original capacity request so
        // the request sees the exact stack extent that canonical Allocate sees.
        self.materialize_source_roots(site, receipt, 0, None)?;
        let owner_preemptible = self.original.dispatcher.preemptible;
        let capacity_satisfied =
            self.original
                .with_process_state(|process, request, published| {
                    if *published {
                        return Err(NativeLocalCallEntryRefusal::Stale);
                    }
                    let Some(state) = process.native_local_call.active.as_ref() else {
                        return Err(NativeLocalCallEntryRefusal::Stale);
                    };
                    if state.generation != request.generation
                        || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                        || process.y_top != state.base_y
                        || process.stack_words != state.base_words
                        || dreamvm_gc::young_alloc_capacity_facts().stack_words()
                            != process.stack_words
                    {
                        return Err(NativeLocalCallEntryRefusal::Stale);
                    }
                    process.record_gc_live(u32::from(live));
                    Ok(dreamvm_gc::request_young_capacity(
                        usize::from(slots).saturating_add(1),
                    ))
                })??;
        if !capacity_satisfied && owner_preemptible {
            self.publish_current_source(receipt)?;
            return Ok(NativeBorrowedLoopStep::Retire(
                NativeBorrowedLoopExit::AllocationRefused,
            ));
        }

        let owner_source = self.owner_source;
        self.original
            .with_process_state(|process, request, published| {
                if *published {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                let Some(state) = process.native_local_call.active.as_ref() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                if state.generation != request.generation
                    || !Arc::ptr_eq(&state.owner.0, &request.owner.0)
                    || state.source != owner_source
                    || process.ip != owner_source.offset.index()
                {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                }
                process.open_y_frame(usize::from(slots));
                let Some(state) = process.native_local_call.active.as_mut() else {
                    return Err(NativeLocalCallEntryRefusal::Stale);
                };
                state.source = successor.source;
                state.resume = successor.source.offset.index() as u64 + 1;
                state.paid = None;
                process.ip = successor.source.offset.index();
                process.fcalls = receipt.fcalls;
                Ok(())
            })??;
        self.original.dispatcher.slot_steps = receipt.slot_steps_after;
        self.owner_source = successor.source;
        self.physical_y_slots = slots;
        self.materialized_roles = register_roles(successor.registers_before);
        let mut small = receipt.small;
        for index in 16 + usize::from(slots)..18 {
            let bit = 1u32 << index;
            small.mask &= !bit;
            small.values[index] = 0;
        }
        self.snapshot_successor_receipt(
            successor,
            receipt.counter,
            small,
            receipt.slot_steps_after,
            Some(live),
        )
        .map(|receipt| NativeBorrowedLoopStep::Continue {
            successor_ordinal,
            receipt,
        })
    }

    /// Materialize canonical process state and publish an exact source exit.
    pub fn publish_before_instruction_exit(
        &mut self,
        receipt: NativeBorrowedLoopSourceReceipt,
        exit: NativeBorrowedLoopExit,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        self.validate_owner_cursor()?;
        let site = self.validate_source_receipt(receipt)?;
        if receipt.logical_frame != site.pre_frame {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }
        self.validate_poll_receipt(receipt)?;
        match exit {
            NativeBorrowedLoopExit::Deopt => {
                if receipt.paid_debit.is_some() && self.source_poll_would_yield(receipt) {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            NativeBorrowedLoopExit::Budget => {
                if receipt.paid_debit != Some(site.opcode_debit)
                    || !self.source_poll_would_yield(receipt)
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            NativeBorrowedLoopExit::Epoch => {
                if receipt.paid_debit != Some(site.opcode_debit)
                    || self.source_poll_would_yield(receipt)
                    || self.code_epoch.load(Ordering::Acquire) == self.observed_code_epoch
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            NativeBorrowedLoopExit::TraceChanged => {
                if receipt.paid_debit != Some(site.opcode_debit)
                    || self.source_poll_would_yield(receipt)
                    || self.code_epoch.load(Ordering::Acquire) != self.observed_code_epoch
                    || self.trace_pattern_generation.load(Ordering::Acquire)
                        == self.observed_trace_pattern_generation
                {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            }
            NativeBorrowedLoopExit::AllocationRefused => {
                return Err(NativeLocalCallEntryRefusal::Publication);
            }
        }

        self.prepare_loop_arguments_for_source(site.ordinal)?;
        self.materialize_source_roots(site, receipt, 0, receipt.gc_live)?;
        self.publish_current_source(receipt)?;
        Ok(NativeBorrowedLoopStep::Retire(exit))
    }

    /// Retain a pending dispatcher result for retrieval after the C ABI call.
    ///
    /// Returns the unchanged error if another output is already retained.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged move-only interpreter error"
    )]
    pub fn retain_pending_output(&mut self, error: InterpError) -> Result<(), InterpError> {
        if self.output.is_some() {
            return Err(error);
        }
        self.output = Some(NativeBorrowedLoopInvocationOutput::Pending(error));
        Ok(())
    }

    /// Retain a caught framework panic without unwinding across the C ABI.
    ///
    /// Returns the unchanged payload if an output is already retained.
    #[allow(
        clippy::result_large_err,
        reason = "refusal returns the unchanged caught framework payload"
    )]
    pub fn retain_framework_panic(
        &mut self,
        payload: Box<dyn core::any::Any + Send>,
    ) -> Result<(), Box<dyn core::any::Any + Send>> {
        if self.output.is_some() {
            return Err(payload);
        }
        self.output = Some(NativeBorrowedLoopInvocationOutput::FrameworkPanic(payload));
        Ok(())
    }

    /// Transfer the exact pending result or caught panic to the outer caller.
    #[must_use]
    pub fn take_output(&mut self) -> Option<NativeBorrowedLoopInvocationOutput> {
        self.output.take()
    }

    fn source_poll_would_yield(&self, receipt: NativeBorrowedLoopSourceReceipt) -> bool {
        receipt.yield_enabled
            && (P::YieldStrategy::should_yield(receipt.fcalls)
                || receipt.slot_steps_after >= NATIVE_SLOT_STEP_CAP
                || receipt.young_pressure)
    }

    /// Apply the exact tail transfer only after a source proves that the
    /// generated cursor has reached the next iteration's pre-effect prefix.
    fn prepare_loop_arguments_for_source(
        &mut self,
        source_ordinal: u32,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        if !self.backedge_transfer_pending || source_ordinal > self.plan.shape().effect_call {
            return Ok(());
        }
        let arity = usize::try_from(self.plan.shape().arity)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication)?;
        let count_argument = usize::from(self.plan.shape().count_argument);
        if arity > self.argument_bindings.len() || count_argument >= arity {
            return Err(NativeLocalCallEntryRefusal::Publication);
        }

        let previous = self.argument_bindings;
        let mut next = previous;
        for index in 0..arity {
            let role = self
                .plan
                .backedge_argument_role(index as u16)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if index == count_argument {
                if role != BorrowedLoopValue::CounterMinusOne {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
                next[index] = BorrowedLoopValue::Counter;
                continue;
            }
            next[index] = match role {
                BorrowedLoopValue::LoopCarriedArgument(source) => {
                    let source = usize::from(source);
                    if source >= arity
                        || source == count_argument
                        || matches!(
                            previous[source],
                            BorrowedLoopValue::Unknown
                                | BorrowedLoopValue::Counter
                                | BorrowedLoopValue::CounterMinusOne
                        )
                    {
                        return Err(NativeLocalCallEntryRefusal::Publication);
                    }
                    // Keep the sealed logical source identity. Its exact
                    // physical root is found in the producer's current
                    // materialized role map, where LoopCarriedArgument is a
                    // distinct label from a newer EffectResult.
                    BorrowedLoopValue::LoopCarriedArgument(source as u16)
                }
                BorrowedLoopValue::EffectResult => BorrowedLoopValue::EffectResult,
                BorrowedLoopValue::Literal(
                    value @ (dreamvm_ir::ModuleValue::Small(_)
                    | dreamvm_ir::ModuleValue::Atom(_)
                    | dreamvm_ir::ModuleValue::Nil),
                ) => BorrowedLoopValue::Literal(value),
                BorrowedLoopValue::Argument(_)
                | BorrowedLoopValue::Counter
                | BorrowedLoopValue::CounterMinusOne
                | BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Image(_))
                | BorrowedLoopValue::Unknown => {
                    return Err(NativeLocalCallEntryRefusal::Publication);
                }
            };
        }
        self.argument_bindings = next;
        self.backedge_transfer_pending = false;
        Ok(())
    }

    fn validate_poll_receipt(
        &self,
        receipt: NativeBorrowedLoopSourceReceipt,
    ) -> Result<(), NativeLocalCallEntryRefusal> {
        let yield_enabled = self.original.dispatcher.preemptible && P::ALLOW_PREEMPTION;
        if receipt.yield_enabled != yield_enabled
            || receipt.young_pressure != dreamvm_gc::young_alloc_pressure()
        {
            return Err(NativeLocalCallEntryRefusal::Stale);
        }
        Ok(())
    }
}

fn register_at(index: usize) -> Register {
    if index < 16 {
        Register::X(index as u16)
    } else {
        Register::Y((index - 16) as u16)
    }
}

fn register_roles(registers: BorrowedLoopRegisterState) -> [BorrowedLoopValue; 18] {
    core::array::from_fn(|index| registers.value(register_at(index)))
}

fn is_source_atomic_loop_tail_deallocation(
    request: &NativeLocalCallEntryRequest,
    plan: &BorrowedLoopPlan,
) -> bool {
    let Some(site) = plan.sites().get(plan.shape().deallocate as usize) else {
        return false;
    };
    if site.ordinal != plan.shape().deallocate
        || site.source.function != plan.execution().source
        || !matches!(
            site.operation,
            BorrowedLoopOperation::Deallocate { slots }
                if slots == plan.shape().frame_slots
        )
    {
        return false;
    }
    request
        .owner
        .module()
        .is_source_atomic_tail_call_deallocation(site.source.offset.index())
}

fn resolve_loop_role_word<P: SchedulingPolicy>(
    process: &ProcessImpl<P>,
    terms: &dreamvm_process::ProcessTermContext<'_>,
    request: &NativeLocalCallEntryRequest,
    physical_roles: &[BorrowedLoopValue; 18],
    physical_y_slots: u16,
    role: BorrowedLoopValue,
    target_index: usize,
    counter: Option<i64>,
    small: NativeBorrowedLoopSmallState,
    argument_bindings: &[BorrowedLoopValue; 16],
) -> Result<ProcessWord, NativeLocalCallEntryRefusal> {
    let role = match role {
        BorrowedLoopValue::Argument(index) | BorrowedLoopValue::LoopCarriedArgument(index) => {
            argument_bindings
                .get(usize::from(index))
                .copied()
                .filter(|binding| *binding != BorrowedLoopValue::Unknown)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?
        }
        role => role,
    };
    match role {
        BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Small(value)) => terms
            .small_word(value)
            .map_err(|_| NativeLocalCallEntryRefusal::Publication),
        BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Atom(atom)) => terms
            .atom_word(request.owner.atom(atom))
            .map_err(|_| NativeLocalCallEntryRefusal::Publication),
        BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Nil) => Ok(process.nil_word),
        BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Image(_))
        | BorrowedLoopValue::Unknown => Err(NativeLocalCallEntryRefusal::Publication),
        BorrowedLoopValue::Counter | BorrowedLoopValue::CounterMinusOne => {
            let bit = 1u32
                .checked_shl(target_index as u32)
                .ok_or(NativeLocalCallEntryRefusal::Publication)?;
            if small.mask & bit != 0 {
                return terms
                    .small_word(small.values[target_index])
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication);
            }
            if role == BorrowedLoopValue::Counter
                && let Some(value) = counter
            {
                return terms
                    .small_word(value)
                    .map_err(|_| NativeLocalCallEntryRefusal::Publication);
            }
            read_materialized_role(process, physical_roles, physical_y_slots, role)
                .ok_or(NativeLocalCallEntryRefusal::Publication)
        }
        BorrowedLoopValue::Argument(_) | BorrowedLoopValue::EffectResult => {
            read_materialized_role(process, physical_roles, physical_y_slots, role)
                .ok_or(NativeLocalCallEntryRefusal::Publication)
        }
        // The one-hop argument binding can itself be a carried-argument role.
        // It is now an exact source-plan label for the physical root at this
        // generation, distinct from a newer EffectResult in another slot.
        BorrowedLoopValue::LoopCarriedArgument(_) => {
            read_materialized_role(process, physical_roles, physical_y_slots, role)
                .ok_or(NativeLocalCallEntryRefusal::Publication)
        }
    }
}

fn read_materialized_role<P: SchedulingPolicy>(
    process: &ProcessImpl<P>,
    physical_roles: &[BorrowedLoopValue; 18],
    physical_y_slots: u16,
    role: BorrowedLoopValue,
) -> Option<ProcessWord> {
    let index = physical_roles
        .iter()
        .enumerate()
        .find_map(|(index, candidate)| {
            (*candidate == role && (index < 16 || index - 16 < usize::from(physical_y_slots)))
                .then_some(index)
        })
        .or_else(|| {
            let BorrowedLoopValue::Argument(argument) = role else {
                return None;
            };
            physical_roles
                .iter()
                .enumerate()
                .find_map(|(index, candidate)| {
                    (*candidate == BorrowedLoopValue::LoopCarriedArgument(argument)
                        && (index < 16 || index - 16 < usize::from(physical_y_slots)))
                    .then_some(index)
                })
        })?;
    match register_at(index) {
        Register::X(index) => process.x_regs.get(usize::from(index)).copied(),
        Register::Y(index) => {
            let physical_index = process.y_top.checked_sub(1 + usize::from(index))?;
            process.y_stack.get(physical_index).copied()
        }
    }
}
