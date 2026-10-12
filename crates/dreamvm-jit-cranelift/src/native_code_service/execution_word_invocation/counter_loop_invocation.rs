//! Private ABI 3.2 entry and callback bridge for the selected counter loop.
//!
//! The original dispatcher remains borrowed for this complete synchronous
//! invocation. Generated code carries only scalar source state between the
//! original CallExt callbacks.

use super::super::*;
use crate::execution_word_lowering::counter_loop_entry_adapter::{
    COUNTER_BOUNDARY_CANONICAL_BASE, COUNTER_BOUNDARY_ENTRY_ALLOCATE,
    COUNTER_BOUNDARY_STOP_BEFORE_SOURCE, COUNTER_STATUS_AFTER_EFFECT_HANDOFF,
    COUNTER_STATUS_BEFORE_INSTRUCTION_DEOPT, COUNTER_STATUS_BUDGET, COUNTER_STATUS_CODE_EPOCH,
    COUNTER_STATUS_CONTINUE, COUNTER_STATUS_PENDING, COUNTER_STATUS_PROTOCOL_FAILURE,
    COUNTER_STATUS_REFUSED, COUNTER_STATUS_TERMINAL, COUNTER_STATUS_TRACE_GENERATION,
    CounterCodePrefix, CounterFramePrefix, CounterRuntimePrefix,
};
use dreamvm_interp::{
    LatencyPolicy, NativeCounterLoopBoundaryMode, NativeCounterLoopInvocationEscape,
    NativeCounterLoopInvocationScope, NativeCounterLoopResult, NativeCounterLoopStep,
    NativeTermControlResult,
};
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::CounterLoopPlan;
use dreamvm_sched::SelectedNativeOutcome;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(crate) struct CounterLoopInvocationResult {
    pub(crate) status: u32,
    pub(crate) output: Option<NativeCounterLoopInvocationEscape>,
}

pub(crate) fn finish(result: CounterLoopInvocationResult) -> SelectedNativeOutcome {
    let (output, panic) = result
        .output
        .map_or((None, None), NativeCounterLoopInvocationEscape::into_parts);
    if let Some(payload) = panic {
        return SelectedNativeOutcome::FrameworkPanic {
            payload,
            displaced: output.map(counter_result_as_term_result),
        };
    }
    match (result.status, output) {
        (COUNTER_STATUS_CONTINUE, None) => SelectedNativeOutcome::ContinueBytecode,
        (COUNTER_STATUS_PENDING, Some(NativeCounterLoopResult::Pending(error))) => {
            SelectedNativeOutcome::Pending(error)
        }
        (
            COUNTER_STATUS_AFTER_EFFECT_HANDOFF,
            Some(NativeCounterLoopResult::AfterEffectHandoff {
                pending: Some(error),
            }),
        ) => SelectedNativeOutcome::Pending(error),
        (
            COUNTER_STATUS_AFTER_EFFECT_HANDOFF,
            Some(NativeCounterLoopResult::AfterEffectHandoff { pending: None }),
        ) => SelectedNativeOutcome::ContinueBytecode,
        (COUNTER_STATUS_BUDGET, Some(NativeCounterLoopResult::BudgetBeforeInstruction))
        | (COUNTER_STATUS_CODE_EPOCH, Some(NativeCounterLoopResult::CodeEpochBeforeInstruction))
        | (
            COUNTER_STATUS_TRACE_GENERATION,
            Some(NativeCounterLoopResult::TraceGenerationBeforeInstruction),
        )
        | (
            COUNTER_STATUS_BEFORE_INSTRUCTION_DEOPT,
            Some(NativeCounterLoopResult::BeforeInstructionDeopt),
        )
        | (COUNTER_STATUS_REFUSED, None) => SelectedNativeOutcome::ContinueBytecode,
        (status, output) if status == COUNTER_STATUS_PROTOCOL_FAILURE => {
            SelectedNativeOutcome::ProtocolFailure {
                displaced: output.map(counter_result_as_term_result),
            }
        }
        (_, output) => SelectedNativeOutcome::ProtocolFailure {
            displaced: output.map(counter_result_as_term_result),
        },
    }
}

fn counter_result_as_term_result(result: NativeCounterLoopResult) -> NativeTermControlResult {
    match result {
        NativeCounterLoopResult::Pending(error) => NativeTermControlResult::Pending(error),
        NativeCounterLoopResult::AfterEffectHandoff { pending } => {
            NativeTermControlResult::AfterEffectHandoff { pending }
        }
        NativeCounterLoopResult::BudgetBeforeInstruction => {
            NativeTermControlResult::BudgetBeforeInstruction
        }
        NativeCounterLoopResult::CodeEpochBeforeInstruction => {
            NativeTermControlResult::EpochBeforeInstruction
        }
        NativeCounterLoopResult::TraceGenerationBeforeInstruction
        | NativeCounterLoopResult::BeforeInstructionDeopt => {
            NativeTermControlResult::BeforeInstructionDeopt
        }
    }
}

pub(crate) fn invoke<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    text: Option<&TextArtifact>,
    packet: &'plan CounterLoopPlan,
    scope: &mut NativeCounterLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        LatencyPolicy,
    >,
) -> CounterLoopInvocationResult {
    let scalars = match scope.initial_scalars() {
        Ok(scalars) => scalars,
        Err(_) => return refused(scope),
    };
    let Some(entry) = text.and_then(|text| text.qualified_counter_loop_entry(packet)) else {
        return refused(scope);
    };
    if !scope.matches_plan(packet) {
        return refused(scope);
    }
    let Ok(observed_code_epoch) = scope.observed_code_epoch() else {
        return refused(scope);
    };
    let source_ordinal = packet.entry();
    let mut runtime = CounterRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 2),
            AbiLayout::of::<CounterRuntimePrefix<'_>>(),
        ),
        call_ext,
        boundary,
        code_epoch: scope.code_epoch(),
        selected_trace_generation: scope.trace_pattern_generation(),
    };
    let code = CounterCodePrefix {
        header: AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(3, 2),
            AbiLayout::of::<CounterCodePrefix<'_>>(),
        ),
        packet,
        observed_code_epoch,
        captured_trace_generation: scope.captured_trace_pattern_generation(),
    };
    let mut frame = CounterFramePrefix {
        header: AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            AbiVersion::new(3, 2),
            AbiLayout::of::<CounterFramePrefix<'_, '_, '_, '_, '_, '_, '_>>(),
        ),
        lender: scope,
        source_ordinal,
        small_counter: scalars.small_counter,
        fcalls: scalars.fcalls,
        steps: scalars.steps,
        young_pressure: scalars.young_pressure,
    };

    // SAFETY: `qualified_counter_loop_entry` returns executable text from this
    // exact selected artifact after its packet and physical-layout commitments
    // match. The synchronous entry consumes only the three stack prefixes
    // above, whose original Dispatcher lender remains borrowed until return.
    let status = unsafe {
        let entry: unsafe extern "C" fn(
            *mut CounterRuntimePrefix<'_>,
            *const CounterCodePrefix<'_>,
            *mut CounterFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&mut runtime, &code, &mut frame)
    };
    let output = frame.lender.take_output();
    CounterLoopInvocationResult { status, output }
}

fn refused<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    scope: &mut NativeCounterLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        LatencyPolicy,
    >,
) -> CounterLoopInvocationResult {
    CounterLoopInvocationResult {
        status: COUNTER_STATUS_REFUSED,
        output: scope.take_output(),
    }
}

extern "C" fn call_ext<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: *mut CounterRuntimePrefix<'outer>,
    code: *const CounterCodePrefix<'plan>,
    frame: *mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    ordinal: u32,
) -> u32 {
    with_prefixes(runtime, code, frame, |_runtime, _code, frame| {
        let _caught = dreamvm_resources::CaughtDispatch::new();
        match frame.lender.call_ext(
            ordinal,
            frame.small_counter,
            frame.fcalls,
            frame.steps,
            frame.young_pressure,
        ) {
            Ok(NativeCounterLoopStep::Continue) => refresh_poll_shadows(frame)
                .map_or(COUNTER_STATUS_PROTOCOL_FAILURE, |_| COUNTER_STATUS_CONTINUE),
            Ok(step) => status_for_step(step),
            Err(_) => COUNTER_STATUS_PROTOCOL_FAILURE,
        }
    })
}

extern "C" fn boundary<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: *mut CounterRuntimePrefix<'outer>,
    code: *const CounterCodePrefix<'plan>,
    frame: *mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    ordinal: u32,
    mode: u32,
) -> u32 {
    let mode = match mode {
        COUNTER_BOUNDARY_ENTRY_ALLOCATE => NativeCounterLoopBoundaryMode::EntryAllocate,
        COUNTER_BOUNDARY_STOP_BEFORE_SOURCE => NativeCounterLoopBoundaryMode::StopBeforeSource,
        COUNTER_BOUNDARY_CANONICAL_BASE => NativeCounterLoopBoundaryMode::CanonicalBase,
        _ => return COUNTER_STATUS_PROTOCOL_FAILURE,
    };
    with_prefixes(runtime, code, frame, |_runtime, _code, frame| {
        let _caught = dreamvm_resources::CaughtDispatch::new();
        match frame.lender.boundary(
            ordinal,
            mode,
            frame.small_counter,
            frame.fcalls,
            frame.steps,
            frame.young_pressure,
        ) {
            Ok(NativeCounterLoopStep::Continue)
                if mode == NativeCounterLoopBoundaryMode::EntryAllocate =>
            {
                refresh_poll_shadows(frame)
                    .map_or(COUNTER_STATUS_PROTOCOL_FAILURE, |_| COUNTER_STATUS_CONTINUE)
            }
            Ok(step) => status_for_step(step),
            Err(_) => COUNTER_STATUS_PROTOCOL_FAILURE,
        }
    })
}

fn with_prefixes<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: *mut CounterRuntimePrefix<'outer>,
    code: *const CounterCodePrefix<'plan>,
    frame: *mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    callback: impl FnOnce(
        &CounterRuntimePrefix<'outer>,
        &CounterCodePrefix<'plan>,
        &mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    ) -> u32,
) -> u32 {
    if runtime.is_null() || code.is_null() || frame.is_null() {
        return COUNTER_STATUS_PROTOCOL_FAILURE;
    }
    // SAFETY: The checked ABI entry passes the exact invocation-local prefixes
    // back to these callbacks, and the generated body stops before returning.
    let (runtime, code, frame) = unsafe { (&*runtime, &*code, &mut *frame) };
    match catch_unwind(AssertUnwindSafe(|| {
        if !valid_prefixes(runtime, code, frame) || !frame.lender.matches_plan(code.packet) {
            return COUNTER_STATUS_PROTOCOL_FAILURE;
        }
        callback(runtime, code, frame)
    })) {
        Ok(status) => status,
        Err(payload) => retain_panic(frame, payload),
    }
}

fn valid_prefixes<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: &CounterRuntimePrefix<'outer>,
    code: &CounterCodePrefix<'plan>,
    frame: &mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
) -> bool {
    let version = AbiVersion::new(3, 2);
    let geometry =
        crate::execution_word_lowering::counter_loop_entry_adapter::counter_loop_prefix_geometry();
    valid_header(
        &runtime.header,
        AbiKind::RUNTIME_CTX,
        version,
        geometry.runtime,
    ) && valid_header(&code.header, AbiKind::CODE_CTX, version, geometry.code)
        && valid_header(
            &frame.header,
            AbiKind::NATIVE_FRAME,
            version,
            geometry.frame,
        )
        && core::ptr::eq(runtime.code_epoch, frame.lender.code_epoch())
        && core::ptr::eq(
            runtime.selected_trace_generation,
            frame.lender.trace_pattern_generation(),
        )
        && frame.lender.observed_code_epoch().is_ok_and(|observed| {
            observed == code.observed_code_epoch
                && frame.lender.captured_trace_pattern_generation()
                    == code.captured_trace_generation
        })
}

fn valid_header(header: &AbiHeader, kind: AbiKind, version: AbiVersion, layout: AbiLayout) -> bool {
    header.magic() == &dreamvm_native_code::ABI_MAGIC
        && header.kind() == kind
        && header.version() == version
        && header.layout() == layout
}

fn refresh_poll_shadows<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    frame: &mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
) -> Result<(), ()> {
    let (fcalls, young_pressure) = frame.lender.current_poll_shadows().map_err(|_| ())?;
    frame.fcalls = fcalls;
    frame.young_pressure = young_pressure;
    Ok(())
}

fn retain_panic<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    frame: &mut CounterFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    payload: Box<dyn core::any::Any + Send>,
) -> u32 {
    match frame.lender.retain_framework_panic(payload) {
        Ok(()) => COUNTER_STATUS_TERMINAL,
        Err(_unchanged_payload) => std::process::abort(),
    }
}

fn status_for_step(step: NativeCounterLoopStep) -> u32 {
    match step {
        NativeCounterLoopStep::Continue => COUNTER_STATUS_CONTINUE,
        NativeCounterLoopStep::Pending => COUNTER_STATUS_PENDING,
        NativeCounterLoopStep::Terminal => COUNTER_STATUS_TERMINAL,
        NativeCounterLoopStep::ProtocolFailure => COUNTER_STATUS_PROTOCOL_FAILURE,
        NativeCounterLoopStep::BeforeInstructionDeopt => COUNTER_STATUS_BEFORE_INSTRUCTION_DEOPT,
        NativeCounterLoopStep::Budget => COUNTER_STATUS_BUDGET,
        NativeCounterLoopStep::CodeEpoch => COUNTER_STATUS_CODE_EPOCH,
        NativeCounterLoopStep::Refused => COUNTER_STATUS_REFUSED,
        NativeCounterLoopStep::AfterEffectHandoff => COUNTER_STATUS_AFTER_EFFECT_HANDOFF,
        NativeCounterLoopStep::TraceGeneration => COUNTER_STATUS_TRACE_GENERATION,
    }
}
