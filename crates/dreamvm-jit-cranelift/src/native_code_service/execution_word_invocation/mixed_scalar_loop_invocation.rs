//! Private ABI 3.3 invocation under the original mixed-loop Dispatcher loan.
//!
//! The only machine call uses bytes qualified from the selected artifact and
//! exact packet. Runtime, code, and frame prefixes borrow stack-local typed
//! state for that synchronous call. The callback checks prefix geometry and
//! exact plan, epoch, and scope identity before touching its lender. This
//! module is compiled only by the default-off `scoped-term-control-jit`
//! feature; all operation effects, pending output, and caught panic remain in
//! the original Dispatcher and are settled after the borrower is restored.
use super::*;
use crate::execution_word_lowering::mixed_scalar_loop_entry_adapter as abi;
use dreamvm_interp::{
    NativeMixedScalarLoopExit, NativeMixedScalarLoopFrame, NativeMixedScalarLoopInvocationScope,
    NativeTermControlInvocationEscape, NativeTermControlResult, NativeTermControlStep,
};
use dreamvm_native_code::{ABI_MAGIC, AbiHeader, AbiKind, AbiLayout, AbiRequirement, AbiVersion};
use dreamvm_native_statepoint::MixedScalarLoopPlan;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(super) struct MixedContinuation {
    request: NativeLocalCallEntryRequest,
    binding: CodeBindingLease,
    resume_mode: MixedResumeMode,
}

#[cfg(test)]
impl Drop for MixedContinuation {
    fn drop(&mut self) {
        if self.resume_mode == MixedResumeMode::RetireBeforeBytecode {
            record_budget_retirement();
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MixedResumeMode {
    Generated,
    RetireBeforeBytecode,
}

impl MixedContinuation {
    pub(super) fn new(request: NativeLocalCallEntryRequest, binding: CodeBindingLease) -> Self {
        Self {
            request,
            binding,
            resume_mode: MixedResumeMode::Generated,
        }
    }
}

impl SelectedNativeContinuation for MixedContinuation {
    fn invocation(&self) -> &NativeLocalCallEntryRequest {
        &self.request
    }

    fn requires_process_term_context(&self) -> bool {
        self.resume_mode == MixedResumeMode::Generated
    }

    fn resume_in_scope(
        mut self: Box<Self>,
        mut scope: SelectedNativeRunScope<'_, '_, '_>,
    ) -> SelectedNativeScopedRunResult {
        if self.resume_mode == MixedResumeMode::RetireBeforeBytecode {
            // A budget exit has already published the exact paid source and
            // ended its scheduler slot. Retire this generated invocation only
            // after the next slot restores its owner, then let the ordinary
            // Dispatcher consume the source receipt.
            drop(scope);
            return SelectedNativeScopedRunResult::new(
                SelectedNativeOutcome::ContinueBytecode,
                Some(self),
            );
        }
        let result = {
            let Some(artifact) = self.binding.binding.artifact.as_ref() else {
                return SelectedNativeScopedRunResult::new(
                    SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    Some(self),
                );
            };
            let Some(packet) = artifact.mixed_scalar_loop_packet() else {
                return SelectedNativeScopedRunResult::new(
                    SelectedNativeOutcome::ProtocolFailure { displaced: None },
                    Some(self),
                );
            };
            scope.with_native_mixed_scalar_loop_entry(&self.request, packet, |scope| {
                invoke_mixed(artifact, packet, scope)
            })
        };
        let (outcome, retained) = finish_mixed_invocation(result);
        if retained {
            self.resume_mode = MixedResumeMode::RetireBeforeBytecode;
            SelectedNativeScopedRunResult::new(SelectedNativeOutcome::Yield(self), None)
        } else {
            SelectedNativeScopedRunResult::new(outcome, Some(self))
        }
    }

    fn resume<'store>(
        self: Box<Self>,
        lease: SelectedNativeRunLease<'store>,
    ) -> SelectedNativeRunResult<'store> {
        // Mixed scalar execution requires the exact active Dispatcher. The
        // direct lease path has no same-slot owner, so ordinary bytecode keeps
        // the canonical source and paid-debit receipt.
        drop(self);
        SelectedNativeRunResult::new(lease, SelectedNativeOutcome::ContinueBytecode)
    }
}

struct MixedInvocationResult {
    status: u32,
    output: Option<NativeTermControlInvocationEscape>,
}

#[cfg(test)]
thread_local! {
    static OBSERVATION: std::cell::Cell<super::MixedScalarLoopObservation> = const {
        std::cell::Cell::new(super::MixedScalarLoopObservation {
            entries: 0,
            successful_call_exts: 0,
            last_call_ext: None,
            budget_exits: 0,
            last_budget_exit: None,
            budget_retirements: 0,
            entry_callbacks_before_budget_retirement: 0,
        })
    };
}

#[cfg(test)]
pub(super) fn observation_reset() {
    OBSERVATION.set(super::MixedScalarLoopObservation::default());
}

#[cfg(test)]
pub(super) fn observation_snapshot() -> super::MixedScalarLoopObservation {
    OBSERVATION.get()
}

#[cfg(test)]
fn record_entry() {
    let mut observation = OBSERVATION.get();
    observation.entries = observation.entries.saturating_add(1);
    OBSERVATION.set(observation);
}

#[cfg(test)]
fn record_entry_attempt() {
    let mut observation = OBSERVATION.get();
    if observation.budget_exits > observation.budget_retirements {
        observation.entry_callbacks_before_budget_retirement = observation
            .entry_callbacks_before_budget_retirement
            .saturating_add(1);
    }
    OBSERVATION.set(observation);
}

#[cfg(test)]
fn record_call_ext(receipt: (u32, bool, u32, u64, u64, u32)) {
    let mut observation = OBSERVATION.get();
    observation.successful_call_exts = observation.successful_call_exts.saturating_add(1);
    observation.last_call_ext = Some(receipt);
    OBSERVATION.set(observation);
}

#[cfg(test)]
fn record_budget_exit(receipt: (u32, bool, u32, u32)) {
    let mut observation = OBSERVATION.get();
    observation.budget_exits = observation.budget_exits.saturating_add(1);
    observation.last_budget_exit = Some(receipt);
    OBSERVATION.set(observation);
}

#[cfg(test)]
fn record_budget_retirement() {
    let mut observation = OBSERVATION.get();
    if observation.budget_exits > observation.budget_retirements {
        observation.budget_retirements = observation.budget_retirements.saturating_add(1);
        OBSERVATION.set(observation);
    }
}

/// Invoke text borrowed from the exact selected artifact and generation.
fn invoke_mixed<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    artifact: &SelectedArtifactOwner,
    packet: &'plan MixedScalarLoopPlan,
    scope: &mut NativeMixedScalarLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        dreamvm_interp::LatencyPolicy,
    >,
) -> MixedInvocationResult {
    let Some(entry) = artifact
        .text
        .as_ref()
        .and_then(|text| text.qualified_mixed_scalar_loop_entry(packet))
    else {
        return MixedInvocationResult {
            status: abi::MIXED_STATUS_REFUSED,
            output: scope.take_output(),
        };
    };
    if !scope.matches_plan(packet) {
        return MixedInvocationResult {
            status: abi::MIXED_STATUS_REFUSED,
            output: scope.take_output(),
        };
    }

    let geometry = abi::mixed_scalar_loop_prefix_geometry();
    let mut runtime = abi::MixedScalarLoopRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 3),
            AbiLayout::of::<abi::MixedScalarLoopRuntimePrefix<'_>>(),
        ),
        site: mixed_scalar_loop_site,
        code_epoch: scope.code_epoch(),
    };
    let code = abi::MixedScalarLoopCodePrefix {
        header: AbiHeader::new(AbiKind::CODE_CTX, AbiVersion::new(3, 3), geometry.code),
        packet,
        observed_epoch: scope.observed_epoch(),
    };
    let mut frame = abi::MixedScalarLoopFramePrefix {
        header: AbiHeader::new(AbiKind::NATIVE_FRAME, AbiVersion::new(3, 3), geometry.frame),
        lender: scope,
        source_ordinal: packet.entry(),
        paid_debit: 0,
        paid_present: 0,
        slot_steps: 0,
        fcalls: 0,
        young_pressure: 0,
        yield_enabled: 0,
        base_y_top: 0,
        base_stack_words: 0,
        small_mask: 0,
        reserved_mask: 0,
        small_x0: 0,
        small_x1: 0,
        small_y0: 0,
        small_y1: 0,
    };

    // SAFETY: The qualified entry belongs to this exact artifact and binding.
    // It consumes these stack prefixes synchronously through the closed ABI.
    let status = unsafe {
        let entry: unsafe extern "C" fn(
            *mut abi::MixedScalarLoopRuntimePrefix<'_>,
            *const abi::MixedScalarLoopCodePrefix<'_>,
            *mut abi::MixedScalarLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&mut runtime, &code, &mut frame)
    };
    let output = frame.lender.take_output();
    MixedInvocationResult { status, output }
}

extern "C" fn mixed_scalar_loop_site<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: *mut abi::MixedScalarLoopRuntimePrefix<'outer>,
    code: *const abi::MixedScalarLoopCodePrefix<'plan>,
    frame: *mut abi::MixedScalarLoopFramePrefix<
        'outer,
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
    >,
    mode: u32,
    argument: u32,
) -> u32 {
    if runtime.is_null() || code.is_null() || frame.is_null() {
        return abi::MIXED_STATUS_PROTOCOL_FAILURE;
    }
    // SAFETY: The qualified entry passes the exact prefixes constructed in
    // invoke_mixed, and the call is synchronous under their live lenders.
    let (runtime, code, frame) = unsafe { (&*runtime, &*code, &mut *frame) };
    let geometry = abi::mixed_scalar_loop_prefix_geometry();
    if !header_matches(&runtime.header, AbiKind::RUNTIME_CTX, geometry.runtime)
        || !header_matches(&code.header, AbiKind::CODE_CTX, geometry.code)
        || !header_matches(&frame.header, AbiKind::NATIVE_FRAME, geometry.frame)
        || code.observed_epoch != frame.lender.observed_epoch()
        || !core::ptr::eq(runtime.code_epoch, frame.lender.code_epoch())
        || !frame.lender.matches_plan(code.packet)
    {
        return abi::MIXED_STATUS_PROTOCOL_FAILURE;
    }

    let _caught = dreamvm_resources::CaughtDispatch::new();
    let invoked = catch_unwind(AssertUnwindSafe(|| {
        mixed_scalar_loop_site_inner(code.packet, frame, mode, argument)
    }));
    match invoked {
        Ok(status) => status,
        Err(payload) => match frame.lender.retain_framework_panic(payload) {
            Ok(()) => abi::MIXED_STATUS_PROTOCOL_FAILURE,
            Err(_unchanged_payload) => std::process::abort(),
        },
    }
}

fn mixed_scalar_loop_site_inner(
    packet: &MixedScalarLoopPlan,
    frame: &mut abi::MixedScalarLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
    mode: u32,
    argument: u32,
) -> u32 {
    if frame.reserved_mask != 0 {
        return abi::MIXED_STATUS_PROTOCOL_FAILURE;
    }
    if mode == abi::MIXED_MODE_ENTRY {
        if argument != packet.entry() {
            return abi::MIXED_STATUS_PROTOCOL_FAILURE;
        }
        #[cfg(test)]
        record_entry_attempt();
        let Ok(state) = frame.lender.entry_state(argument) else {
            return abi::MIXED_STATUS_REFUSED;
        };
        #[cfg(test)]
        record_entry();
        write_frame(frame, state);
        return abi::MIXED_STATUS_CONTINUE;
    }
    let Some(mut state) = read_frame(frame) else {
        return abi::MIXED_STATUS_PROTOCOL_FAILURE;
    };
    if !frame.lender.matches_plan(packet) {
        return abi::MIXED_STATUS_PROTOCOL_FAILURE;
    }
    #[cfg(test)]
    let call_ext_receipt = (mode == abi::MIXED_MODE_CALL_EXT).then_some((
        state.source_ordinal,
        state.paid_present,
        state.paid_debit,
        state.base_y_top,
        state.base_stack_words,
        state.small_mask,
    ));
    #[cfg(test)]
    let budget_exit_receipt = (mode == abi::MIXED_MODE_BEFORE_INSTRUCTION_EXIT
        && matches!(
            NativeMixedScalarLoopExit::try_from(argument),
            Ok(NativeMixedScalarLoopExit::Budget)
        ))
    .then_some((
        frame.source_ordinal,
        frame.paid_present != 0,
        frame.paid_debit,
        frame.slot_steps,
    ));
    let step = match mode {
        abi::MIXED_MODE_CANONICAL_SOURCE => frame
            .lender
            .dispatch_prepaid_source(argument, false, &mut state),
        abi::MIXED_MODE_CALL_EXT => frame
            .lender
            .dispatch_prepaid_source(argument, true, &mut state),
        abi::MIXED_MODE_BEFORE_INSTRUCTION_EXIT => {
            let Ok(exit) = NativeMixedScalarLoopExit::try_from(argument) else {
                return abi::MIXED_STATUS_PROTOCOL_FAILURE;
            };
            frame
                .lender
                .publish_before_instruction_exit(frame.source_ordinal, exit, &mut state)
        }
        _ => return abi::MIXED_STATUS_PROTOCOL_FAILURE,
    };
    match step {
        Ok(step) => {
            #[cfg(test)]
            if let Some(receipt) = budget_exit_receipt
                && matches!(&step, NativeTermControlStep::Yield)
            {
                record_budget_exit(receipt);
            }
            #[cfg(test)]
            if let Some(receipt) = call_ext_receipt
                && matches!(&step, NativeTermControlStep::Success { .. })
            {
                record_call_ext(receipt);
            }
            write_frame(frame, state);
            status_for_step(step)
        }
        // A failed canonical callback may follow an after-effect protocol
        // violation. Never fall back to the source and risk replaying it.
        Err(_) => abi::MIXED_STATUS_PROTOCOL_FAILURE,
    }
}

fn read_frame(
    frame: &abi::MixedScalarLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
) -> Option<NativeMixedScalarLoopFrame> {
    if frame.paid_present > 1
        || frame.young_pressure > 1
        || frame.yield_enabled > 1
        || frame.reserved_mask != 0
        || frame.small_mask & !0x0f != 0
    {
        return None;
    }
    Some(NativeMixedScalarLoopFrame {
        source_ordinal: frame.source_ordinal,
        paid_debit: frame.paid_debit,
        paid_present: frame.paid_present != 0,
        slot_steps: frame.slot_steps,
        fcalls: frame.fcalls,
        young_pressure: frame.young_pressure != 0,
        yield_enabled: frame.yield_enabled != 0,
        base_y_top: frame.base_y_top,
        base_stack_words: frame.base_stack_words,
        small_mask: frame.small_mask,
        small: [
            frame.small_x0,
            frame.small_x1,
            frame.small_y0,
            frame.small_y1,
        ],
    })
}

fn write_frame(
    frame: &mut abi::MixedScalarLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
    state: NativeMixedScalarLoopFrame,
) {
    frame.source_ordinal = state.source_ordinal;
    frame.paid_debit = state.paid_debit;
    frame.paid_present = u32::from(state.paid_present);
    frame.slot_steps = state.slot_steps;
    frame.fcalls = state.fcalls;
    frame.young_pressure = u32::from(state.young_pressure);
    frame.yield_enabled = u32::from(state.yield_enabled);
    frame.base_y_top = state.base_y_top;
    frame.base_stack_words = state.base_stack_words;
    frame.small_mask = state.small_mask;
    frame.reserved_mask = 0;
    [
        &mut frame.small_x0,
        &mut frame.small_x1,
        &mut frame.small_y0,
        &mut frame.small_y1,
    ]
    .into_iter()
    .zip(state.small)
    .for_each(|(target, value)| *target = value);
}

fn status_for_step(step: NativeTermControlStep) -> u32 {
    match step {
        NativeTermControlStep::Success { .. } | NativeTermControlStep::BranchFailure { .. } => {
            abi::MIXED_STATUS_CONTINUE
        }
        NativeTermControlStep::Pending => abi::MIXED_STATUS_PENDING,
        NativeTermControlStep::Terminal | NativeTermControlStep::Return => {
            abi::MIXED_STATUS_TERMINAL
        }
        NativeTermControlStep::Yield => abi::MIXED_STATUS_BUDGET,
        NativeTermControlStep::Interrupt => abi::MIXED_STATUS_EPOCH,
        NativeTermControlStep::BeforeInstructionDeopt => abi::MIXED_STATUS_DEOPT,
        NativeTermControlStep::AfterEffectHandoff => abi::MIXED_STATUS_AFTER_EFFECT,
        NativeTermControlStep::RepeatOriginalOpcode => abi::MIXED_STATUS_PROTOCOL_FAILURE,
    }
}

fn header_matches(header: &AbiHeader, kind: AbiKind, layout: AbiLayout) -> bool {
    header.magic() == &ABI_MAGIC
        && header
            .check(AbiRequirement {
                kind,
                minimum_version: AbiVersion::new(3, 3),
                minimum_layout: layout,
            })
            .is_ok()
}

fn finish_mixed_invocation(
    result: Result<MixedInvocationResult, SelectedNativeLoanRefusal>,
) -> (SelectedNativeOutcome, bool) {
    let Ok(result) = result else {
        return (SelectedNativeOutcome::ContinueBytecode, false);
    };
    let (output, panic) = result
        .output
        .map_or((None, None), |escape| escape.into_parts());
    if let Some(payload) = panic {
        return (
            SelectedNativeOutcome::FrameworkPanic {
                payload,
                displaced: output,
            },
            false,
        );
    }
    match (result.status, output) {
        (abi::MIXED_STATUS_TERMINAL, Some(NativeTermControlResult::Return(request))) => {
            (SelectedNativeOutcome::Return(request), false)
        }
        (
            abi::MIXED_STATUS_PENDING | abi::MIXED_STATUS_TERMINAL,
            Some(NativeTermControlResult::Pending(error)),
        ) => (SelectedNativeOutcome::Pending(error), false),
        (abi::MIXED_STATUS_BUDGET, Some(NativeTermControlResult::BudgetBeforeInstruction)) => {
            (SelectedNativeOutcome::ContinueBytecode, true)
        }
        (abi::MIXED_STATUS_EPOCH, Some(NativeTermControlResult::EpochBeforeInstruction))
        | (abi::MIXED_STATUS_DEOPT, Some(NativeTermControlResult::BeforeInstructionDeopt))
        | (abi::MIXED_STATUS_REFUSED, None) => (SelectedNativeOutcome::ContinueBytecode, false),
        (
            abi::MIXED_STATUS_AFTER_EFFECT,
            Some(NativeTermControlResult::AfterEffectHandoff {
                pending: Some(error),
            }),
        ) => (SelectedNativeOutcome::Pending(error), false),
        (
            abi::MIXED_STATUS_AFTER_EFFECT,
            Some(NativeTermControlResult::AfterEffectHandoff { pending: None }),
        ) => (SelectedNativeOutcome::ContinueBytecode, false),
        (_, displaced) => (SelectedNativeOutcome::ProtocolFailure { displaced }, false),
    }
}
