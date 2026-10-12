//! Original-owner lender for a complete source-qualified borrowed loop.
//!
//! This module is available only to the owning default-off JIT feature. Its
//! receipts carry source, frame, reduction and capacity metadata, never term
//! words or addresses into the process register banks.

use super::*;
use dreamvm_ir::FrameState;
use dreamvm_native_statepoint::{BorrowedLoopPlan, BorrowedLoopValue};
use dreamvm_term::YoungAllocCapacityFacts;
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
    /// The original continuation no longer satisfies the sealed receipt.
    ProtocolFailure,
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
            &mut NativeBorrowedLoopInvocationScope<
                'scope,
                'loan,
                'dispatch,
                'heap,
                'plan,
                P,
            >,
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
        let (observed_code_epoch, observed_trace_pattern_generation) =
            original.with_parts(|process, context, request, published| {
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
                Ok((
                    state.observed,
                    state.observed_trace_pattern_generation,
                ))
            })??;
        Ok(Self {
            original,
            plan,
            code_epoch,
            trace_pattern_generation,
            observed_code_epoch,
            observed_trace_pattern_generation,
        })
    }

    /// Observe whether a callback is bound to the exact plan allocation.
    #[must_use]
    pub fn matches_borrowed_loop_plan(&self, plan: &BorrowedLoopPlan) -> bool {
        core::ptr::eq(self.plan, plan)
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
        let slot_steps = self.original.request.slot_steps;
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
            trace_pattern_generation: self
                .trace_pattern_generation
                .load(Ordering::Acquire),
        })
    }

    /// Dispatch the exact effect source through the original Dispatcher.
    pub fn call_ext(
        &mut self,
        _receipt: NativeBorrowedLoopSourceReceipt,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        Err(NativeLocalCallEntryRefusal::Publication)
    }

    /// Preserve the original failed capacity request at one taken Allocate edge.
    pub fn allocation_refusal(
        &mut self,
        _receipt: NativeBorrowedLoopSourceReceipt,
        _slots: u16,
        _live: u16,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        Err(NativeLocalCallEntryRefusal::Publication)
    }

    /// Materialize canonical process state and publish an exact source exit.
    pub fn publish_before_instruction_exit(
        &mut self,
        _receipt: NativeBorrowedLoopSourceReceipt,
        _exit: NativeBorrowedLoopExit,
    ) -> Result<NativeBorrowedLoopStep, NativeLocalCallEntryRefusal> {
        Err(NativeLocalCallEntryRefusal::Publication)
    }
}
