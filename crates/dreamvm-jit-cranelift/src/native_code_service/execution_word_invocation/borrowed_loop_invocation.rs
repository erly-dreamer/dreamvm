//! Invocation adapter for the complete borrowed native loop product.
//!
//! Generated execution remains inside the original Dispatcher loan. Pure
//! loop sources stay in generated code; the original owner handles the one
//! canonical CallExt and exact source exits.

use super::*;
use crate::execution_word_lowering::borrowed_loop_entry_adapter::{
    BorrowedLoopCodePrefix, BorrowedLoopFramePrefix, BorrowedLoopRuntimePrefix,
};
use dreamvm_interp::{
    NativeBorrowedLoopExit, NativeBorrowedLoopInvocationOutput, NativeBorrowedLoopSourceReceipt,
    NativeBorrowedLoopStep, NativeLocalCallEntryMode,
};
use dreamvm_ir::{FrameState, Register};
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion, NativeExecutionProduct};
use dreamvm_native_statepoint::{BorrowedLoopOperation, BorrowedLoopTarget, BorrowedLoopValue};
use dreamvm_sched::{SelectedNativeOutcome, SelectedNativeRunScope, SelectedNativeScopedRunResult};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Weak;

const STATUS_CONTINUE: u32 = 0;
const STATUS_PENDING: u32 = 1;
const STATUS_PROTOCOL_FAILURE: u32 = 3;
const STATUS_DEOPT: u32 = 4;
const STATUS_BUDGET: u32 = 5;
const STATUS_EPOCH: u32 = 6;
const STATUS_REFUSED: u32 = 7;
const STATUS_AFTER_EFFECT_HANDOFF: u32 = 8;
const STATUS_TRACE_CHANGED: u32 = 9;

#[cfg(test)]
thread_local! {
    static OBSERVATION: std::cell::Cell<BorrowedLoopObservation> = const {
        std::cell::Cell::new(BorrowedLoopObservation {
            generated_entries: 0,
            last_entry_status: None,
            call_ext_attempts: 0,
            last_call_ext: None,
            last_call_ext_failure: None,
            last_call_ext_owner_stage: None,
            last_call_ext_materialize_detail: None,
            call_ext_completions: 0,
            budget_exits: 0,
            call_ext_retirements: 0,
            boundary_attempts: 0,
            last_boundary: None,
        })
    };
}

#[cfg(test)]
pub(in crate::native_code_service) fn borrowed_loop_observation_reset() {
    OBSERVATION.set(BorrowedLoopObservation::default());
}

#[cfg(test)]
pub(in crate::native_code_service) fn borrowed_loop_observation_snapshot() -> BorrowedLoopObservation
{
    OBSERVATION.get()
}

#[cfg(test)]
fn observe(update: impl FnOnce(&mut BorrowedLoopObservation)) {
    OBSERVATION.with(|observation| {
        let mut value = observation.get();
        update(&mut value);
        observation.set(value);
    });
}

fn observe_generated_entry() {
    #[cfg(test)]
    observe(|observation| {
        observation.generated_entries = observation.generated_entries.saturating_add(1);
    });
}

fn observe_call_ext_completion() {
    #[cfg(test)]
    observe(|observation| {
        observation.call_ext_completions = observation.call_ext_completions.saturating_add(1);
    });
}

fn observe_call_ext(
    ordinal: u32,
    status: u32,
    failure_stage: u32,
    refusal: Option<dreamvm_interp::NativeLocalCallEntryRefusal>,
    owner_stage: Option<u8>,
    materialize_detail: Option<(u8, Option<u8>, Option<BorrowedLoopValue>)>,
) {
    #[cfg(test)]
    observe(|observation| {
        observation.call_ext_attempts = observation.call_ext_attempts.saturating_add(1);
        observation.last_call_ext = Some((ordinal, status));
        observation.last_call_ext_failure =
            (failure_stage != 0).then_some((ordinal, failure_stage, refusal));
        observation.last_call_ext_owner_stage = owner_stage.map(|stage| (ordinal, stage));
        observation.last_call_ext_materialize_detail =
            materialize_detail.map(|(stage, register, role)| (ordinal, stage, register, role));
    });
    #[cfg(not(test))]
    let _ = (
        ordinal,
        status,
        failure_stage,
        refusal,
        owner_stage,
        materialize_detail,
    );
}

fn observe_entry_status(status: u32) {
    #[cfg(test)]
    observe(|observation| observation.last_entry_status = Some(status));
    #[cfg(not(test))]
    let _ = status;
}

fn observe_budget_exit() {
    #[cfg(test)]
    observe(|observation| {
        observation.budget_exits = observation.budget_exits.saturating_add(1);
    });
}

fn observe_budget_retirement() {
    #[cfg(test)]
    observe(|observation| {
        observation.call_ext_retirements = observation.call_ext_retirements.saturating_add(1);
    });
}

fn observe_boundary(ordinal: u32, exit_code: u32, status: u32) {
    #[cfg(test)]
    observe(|observation| {
        observation.boundary_attempts = observation.boundary_attempts.saturating_add(1);
        observation.last_boundary = Some((ordinal, exit_code, status));
    });
    #[cfg(not(test))]
    let _ = (ordinal, exit_code, status);
}

/// Readiness is tied to one callable generation and the ABI 3.4 product.
pub(super) fn should_nominate(
    service: &NativeCodeService,
    callable: &dreamvm_code_server::CallableGenerationLease,
    entry_ip: usize,
    arity: u32,
    bifs: &BifTable,
) -> bool {
    let product = NativeExecutionProduct::BorrowedNativeLoopAbi34;
    if service.selected_borrowed_loop_entry_ready(callable, entry_ip, arity) {
        return true;
    }
    if !service.observe_cold_product_entry(callable, entry_ip, arity, product) {
        return false;
    }
    let declaration = service
        .inner
        .plan
        .limits()
        .artifact()
        .prebuild_declaration();
    let request = service.request_borrowed_loop_head(
        callable.module().module(),
        entry_ip,
        arity,
        bifs,
        declaration,
    );
    let ready = matches!(&request, NativeTextRequest::Owned)
        && service.selected_borrowed_loop_entry_ready(callable, entry_ip, arity);
    let pending = matches!(&request, NativeTextRequest::Pending(_));
    service.observe_cold_product_result(callable, entry_ip, arity, &request, product);
    drop(request);
    if ready || pending {
        return ready;
    }
    false
}

/// Enter only the exact ready product under the original Dispatcher scope.
pub(super) fn enter_in_scope(
    mut scope: SelectedNativeRunScope<'_, '_, '_>,
    request: NativeLocalCallEntryRequest,
    service: Weak<NativeCodeService>,
) -> Option<SelectedNativeScopedRunResult> {
    if request.is_return_resume() || request.entry_mode() != NativeLocalCallEntryMode::BorrowedLoop
    {
        return None;
    }
    let service = service.upgrade()?;
    if !service.selected_borrowed_loop_entry_ready(
        request.callable(),
        request.entry_ip(),
        request.arity(),
    ) {
        return None;
    }
    let binding = scope.with_native_binding(|server, _bifs| {
        service.bind_callable_product_head(
            server,
            request.callable(),
            Some((request.entry_ip(), request.arity())),
            Some(NativeExecutionProduct::BorrowedNativeLoopAbi34),
        )
    })?;
    let binding = binding.ok()?;
    drop(service);

    let artifact = binding.binding.artifact.as_ref()?;
    let packet = artifact.borrowed_loop_packet()?;
    let text = artifact.text.as_ref()?;
    let entry = text.qualified_borrowed_loop_entry(packet)?;
    let code_epoch = scope.code_epoch_source();
    let trace_generation = scope.trace_pattern_generation_source();

    let invocation = scope.with_native_borrowed_loop_entry(&request, packet, |lender| {
        let receipt = match lender.loop_entry_receipt() {
            Ok(receipt) => receipt,
            Err(_) => return None,
        };
        let entry_site = packet.sites().get(packet.entry() as usize)?;
        if !lender.matches_borrowed_loop_plan(packet)
            || receipt.source_ordinal != packet.entry()
            || receipt.source != entry_site.source
            || receipt.paid_debit.is_some()
            || receipt.slot_steps != request.slot_steps()
        {
            return None;
        }
        let runtime = BorrowedLoopRuntimePrefix::new(
            code_epoch,
            trace_generation,
            call_ext_callback,
            boundary_callback,
        );
        let code = BorrowedLoopCodePrefix::new(
            packet,
            receipt.observed_code_epoch,
            receipt.observed_trace_pattern_generation,
        );
        let mut frame = match BorrowedLoopFramePrefix::new(lender, receipt) {
            Ok(frame) => frame,
            Err(_) => return None,
        };
        observe_generated_entry();
        // SAFETY: the safe artifact loader admitted this exact nonempty ABI
        // 3.4 entry role after validating the closed entry/body/boundary graph,
        // relocations, prefix geometry, and callable generation. The original
        // Dispatcher loan, exact plan, code generation, and trace generation
        // remain borrowed for the complete synchronous call. The frame carries
        // only typed Small shadows and source metadata; roots stay in X/Y.
        let status = unsafe {
            let generated_entry: unsafe extern "C" fn(*const u8, *const u8, *mut u8) -> u32 =
                core::mem::transmute(entry.as_ptr());
            generated_entry(
                (&runtime as *const BorrowedLoopRuntimePrefix<'_>).cast(),
                (&code as *const BorrowedLoopCodePrefix<'_>).cast(),
                (&mut frame as *mut BorrowedLoopFramePrefix<'_, '_, '_, '_, '_, '_>).cast(),
            )
        };
        observe_entry_status(status);
        let output = frame.lender.take_output();
        Some((status, output))
    });

    let (status, output) = invocation.ok().flatten()?;
    let outcome = match (status, output) {
        (STATUS_PENDING, Some(NativeBorrowedLoopInvocationOutput::Pending(error))) => {
            SelectedNativeOutcome::Pending(error)
        }
        (
            STATUS_PROTOCOL_FAILURE,
            Some(NativeBorrowedLoopInvocationOutput::FrameworkPanic(payload)),
        ) => SelectedNativeOutcome::FrameworkPanic {
            payload,
            displaced: None,
        },
        (STATUS_PROTOCOL_FAILURE, _) | (STATUS_PENDING, _) => {
            SelectedNativeOutcome::ProtocolFailure { displaced: None }
        }
        (
            STATUS_DEOPT
            | STATUS_BUDGET
            | STATUS_EPOCH
            | STATUS_REFUSED
            | STATUS_AFTER_EFFECT_HANDOFF
            | STATUS_TRACE_CHANGED,
            None,
        ) => {
            if status == STATUS_BUDGET {
                observe_budget_retirement();
            }
            SelectedNativeOutcome::ContinueBytecode
        }
        // STATUS_CONTINUE is an internal callback result. The body consumes
        // it to keep executing generated sources; it is never a completed
        // entry result. Treat an escaped zero as a packet violation.
        _ => SelectedNativeOutcome::ProtocolFailure { displaced: None },
    };
    Some(SelectedNativeScopedRunResult::after_owner_restore(outcome))
}

extern "C" fn call_ext_callback<'runtime, 'code, 'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>(
    runtime: *const BorrowedLoopRuntimePrefix<'runtime>,
    code: *const BorrowedLoopCodePrefix<'code>,
    frame: *mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
    ordinal: u32,
) -> u32 {
    let mut failure_stage = 0u32;
    let mut refusal = None;
    #[cfg(feature = "test-observability")]
    let mut owner_stage = None;
    #[cfg(not(feature = "test-observability"))]
    let owner_stage = None;
    #[cfg(feature = "test-observability")]
    let mut materialize_detail = None;
    #[cfg(not(feature = "test-observability"))]
    let materialize_detail = None;
    let result = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some((_runtime, code, frame)) = checked_contexts(runtime, code, frame) else {
            failure_stage = 1;
            return STATUS_PROTOCOL_FAILURE;
        };
        let Some(site) = code.packet.sites().get(ordinal as usize).copied() else {
            failure_stage = 2;
            return STATUS_PROTOCOL_FAILURE;
        };
        if site.ordinal != ordinal
            || frame.source_ordinal != ordinal
            || !frame.lender.matches_borrowed_loop_plan(code.packet)
            || !valid_frame_roles(site, frame)
        {
            failure_stage = 3;
            return STATUS_PROTOCOL_FAILURE;
        }
        let Some(receipt) = source_receipt(site, frame) else {
            failure_stage = 4;
            return STATUS_PROTOCOL_FAILURE;
        };
        match frame.lender.call_ext(receipt) {
            Ok(NativeBorrowedLoopStep::Continue {
                successor_ordinal,
                receipt,
            }) => {
                if site.success != Some(BorrowedLoopTarget::Site(successor_ordinal)) {
                    failure_stage = 5;
                    return STATUS_PROTOCOL_FAILURE;
                }
                if frame.set_entry_receipt(receipt).is_err() {
                    failure_stage = 6;
                    return STATUS_PROTOCOL_FAILURE;
                }
                observe_call_ext_completion();
                STATUS_CONTINUE
            }
            Ok(step) => {
                let status = retain_step(frame.lender, step);
                if status == STATUS_PROTOCOL_FAILURE {
                    failure_stage = 7;
                }
                status
            }
            Err(error) => {
                refusal = Some(error);
                failure_stage = 8;
                #[cfg(feature = "test-observability")]
                {
                    owner_stage = frame.lender.last_call_ext_stage().map(|stage| stage as u8);
                    if owner_stage == Some(7) {
                        materialize_detail = frame
                            .lender
                            .last_call_ext_materialize_detail()
                            .map(|(stage, register, role)| (stage as u8, register, role));
                    }
                }
                STATUS_PROTOCOL_FAILURE
            }
        }
    }));
    let status = match result {
        Ok(status) => status,
        Err(payload) => {
            failure_stage = 9;
            // SAFETY: the callback received the frame from the sealed generated
            // entry and is still within that synchronous invocation.
            let retained = unsafe {
                frame
                    .as_mut()
                    .is_some_and(|frame| frame.lender.retain_framework_panic(payload).is_ok())
            };
            let _ = retained;
            STATUS_PROTOCOL_FAILURE
        }
    };
    observe_call_ext(
        ordinal,
        status,
        failure_stage,
        refusal,
        owner_stage,
        materialize_detail,
    );
    status
}

extern "C" fn boundary_callback<'runtime, 'code, 'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>(
    runtime: *const BorrowedLoopRuntimePrefix<'runtime>,
    code: *const BorrowedLoopCodePrefix<'code>,
    frame: *mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
    ordinal: u32,
    exit_code: u32,
) -> u32 {
    let result = catch_unwind(AssertUnwindSafe(|| unsafe {
        let Some((_runtime, code, frame)) = checked_contexts(runtime, code, frame) else {
            return STATUS_PROTOCOL_FAILURE;
        };
        let Some(site) = code.packet.sites().get(ordinal as usize).copied() else {
            return STATUS_PROTOCOL_FAILURE;
        };
        if site.ordinal != ordinal
            || frame.source_ordinal != ordinal
            || !frame.lender.matches_borrowed_loop_plan(code.packet)
            || !valid_frame_roles(site, frame)
        {
            return STATUS_PROTOCOL_FAILURE;
        }
        let Some(receipt) = source_receipt(site, frame) else {
            return STATUS_PROTOCOL_FAILURE;
        };
        if exit_code == NativeBorrowedLoopExit::AllocationRefused as u32 {
            let BorrowedLoopOperation::Allocate { slots, live } = site.operation else {
                return STATUS_PROTOCOL_FAILURE;
            };
            return match frame.lender.allocation_refusal(receipt, slots, live) {
                Ok(NativeBorrowedLoopStep::Continue {
                    successor_ordinal,
                    receipt,
                }) => {
                    if site.success != Some(BorrowedLoopTarget::Site(successor_ordinal))
                        || frame.set_entry_receipt(receipt).is_err()
                    {
                        STATUS_PROTOCOL_FAILURE
                    } else {
                        STATUS_CONTINUE
                    }
                }
                Ok(step) => retain_step(frame.lender, step),
                Err(_) => STATUS_PROTOCOL_FAILURE,
            };
        }
        let Some(exit) = decode_exit(exit_code) else {
            return STATUS_PROTOCOL_FAILURE;
        };
        match frame.lender.publish_before_instruction_exit(receipt, exit) {
            Ok(NativeBorrowedLoopStep::Retire(actual)) if actual == exit => {
                if exit == NativeBorrowedLoopExit::Budget {
                    observe_budget_exit();
                }
                status_for_exit(exit)
            }
            Ok(step) => retain_step(frame.lender, step),
            Err(_) => STATUS_PROTOCOL_FAILURE,
        }
    }));
    let status = match result {
        Ok(status) => status,
        Err(payload) => {
            // SAFETY: the callback received the frame from the sealed generated
            // entry and is still within that synchronous invocation.
            let _ = unsafe {
                frame
                    .as_mut()
                    .map(|frame| frame.lender.retain_framework_panic(payload))
            };
            STATUS_PROTOCOL_FAILURE
        }
    };
    observe_boundary(ordinal, exit_code, status);
    status
}

unsafe fn checked_contexts<'runtime, 'code, 'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>(
    runtime: *const BorrowedLoopRuntimePrefix<'runtime>,
    code: *const BorrowedLoopCodePrefix<'code>,
    frame: *mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
) -> Option<(
    &'runtime BorrowedLoopRuntimePrefix<'runtime>,
    &'code BorrowedLoopCodePrefix<'code>,
    &'frame mut BorrowedLoopFramePrefix<'frame, 'scope, 'loan, 'dispatch, 'heap, 'plan>,
)> {
    if runtime.is_null() || code.is_null() || frame.is_null() {
        return None;
    }
    // SAFETY: generated entry receives these pointers only from the local Rust
    // stack prefixes constructed by enter_in_scope. Null checks reject invalid
    // machine values before forming references.
    let (runtime, code, frame) = unsafe { (&*runtime, &*code, &mut *frame) };
    let expected_runtime = AbiHeader::new(
        AbiKind::RUNTIME_CTX,
        AbiVersion::new(3, 4),
        AbiLayout::of::<BorrowedLoopRuntimePrefix<'_>>(),
    );
    let expected_code = AbiHeader::new(
        AbiKind::CODE_CTX,
        AbiVersion::new(3, 4),
        AbiLayout::of::<BorrowedLoopCodePrefix<'_>>(),
    );
    let expected_frame = AbiHeader::new(
        AbiKind::NATIVE_FRAME,
        AbiVersion::new(3, 4),
        AbiLayout::of::<BorrowedLoopFramePrefix<'_, '_, '_, '_, '_, '_>>(),
    );
    (runtime.header == expected_runtime
        && code.header == expected_code
        && frame.header == expected_frame)
        .then_some((runtime, code, frame))
}

fn source_receipt(
    site: dreamvm_native_statepoint::BorrowedLoopSite,
    frame: &BorrowedLoopFramePrefix<'_, '_, '_, '_, '_, '_>,
) -> Option<NativeBorrowedLoopSourceReceipt> {
    if frame.paid_present > 1 || (frame.paid_present == 0 && frame.paid_debit != 0) {
        return None;
    }
    let paid_debit = (frame.paid_present == 1).then_some(frame.paid_debit);
    let expected_steps = if paid_debit.is_some() {
        frame.slot_steps_before.saturating_add(site.slot_step_cost)
    } else {
        frame.slot_steps_before
    };
    if frame.slot_steps_after != expected_steps {
        return None;
    }
    let logical_frame = match (frame.logical_frame, frame.logical_frame_slots) {
        (0, 0) => FrameState::NoFrame,
        (1, slots) => FrameState::Open {
            slots: u16::try_from(slots).ok()?,
        },
        _ => return None,
    };
    let small = dreamvm_interp::NativeBorrowedLoopSmallState {
        mask: frame.small_mask,
        values: frame.small_values,
    };
    let mut expected_mask = 0u32;
    let mut counter = None;
    for index in 0..18usize {
        let register = register_at(index);
        match site.registers_before.value(register) {
            BorrowedLoopValue::Counter => {
                expected_mask |= 1u32 << index;
                let value = if small.mask & (1u32 << index) != 0 {
                    Some(small.values[index])
                } else {
                    None
                }?;
                counter.get_or_insert(value);
            }
            BorrowedLoopValue::CounterMinusOne
            | BorrowedLoopValue::Literal(dreamvm_ir::ModuleValue::Small(_)) => {
                expected_mask |= 1u32 << index;
            }
            _ => {}
        }
    }
    if expected_mask != small.mask || frame.yield_enabled > 1 || frame.young_pressure > 1 {
        return None;
    }
    Some(NativeBorrowedLoopSourceReceipt {
        source_ordinal: site.ordinal,
        source: site.source,
        paid_debit,
        slot_steps_before: frame.slot_steps_before,
        slot_steps_after: frame.slot_steps_after,
        fcalls: frame.fcalls,
        counter,
        small,
        logical_frame,
        gc_live: (frame.gc_live_present == 1)
            .then(|| u16::try_from(frame.gc_live).ok())
            .flatten(),
        yield_enabled: frame.yield_enabled == 1,
        young_pressure: frame.young_pressure == 1,
    })
}

fn valid_frame_roles(
    site: dreamvm_native_statepoint::BorrowedLoopSite,
    frame: &BorrowedLoopFramePrefix<'_, '_, '_, '_, '_, '_>,
) -> bool {
    frame.gc_live_present <= 1
        && (frame.gc_live_present == 0 || u16::try_from(frame.gc_live).is_ok())
        && source_receipt(site, frame).is_some()
}

fn register_at(index: usize) -> Register {
    if index < 16 {
        Register::X(index as u16)
    } else {
        Register::Y((index - 16) as u16)
    }
}

fn decode_exit(exit: u32) -> Option<NativeBorrowedLoopExit> {
    Some(match exit {
        value if value == NativeBorrowedLoopExit::Deopt as u32 => NativeBorrowedLoopExit::Deopt,
        value if value == NativeBorrowedLoopExit::Budget as u32 => NativeBorrowedLoopExit::Budget,
        value if value == NativeBorrowedLoopExit::Epoch as u32 => NativeBorrowedLoopExit::Epoch,
        value if value == NativeBorrowedLoopExit::TraceChanged as u32 => {
            NativeBorrowedLoopExit::TraceChanged
        }
        _ => return None,
    })
}

fn status_for_exit(exit: NativeBorrowedLoopExit) -> u32 {
    match exit {
        NativeBorrowedLoopExit::Deopt => STATUS_DEOPT,
        NativeBorrowedLoopExit::Budget => STATUS_BUDGET,
        NativeBorrowedLoopExit::Epoch => STATUS_EPOCH,
        NativeBorrowedLoopExit::AllocationRefused => STATUS_REFUSED,
        NativeBorrowedLoopExit::TraceChanged => STATUS_TRACE_CHANGED,
    }
}

fn retain_step(
    lender: &mut dreamvm_interp::NativeBorrowedLoopInvocationScope<
        '_,
        '_,
        '_,
        '_,
        '_,
        dreamvm_interp::LatencyPolicy,
    >,
    step: NativeBorrowedLoopStep,
) -> u32 {
    match step {
        NativeBorrowedLoopStep::Continue { .. } => STATUS_PROTOCOL_FAILURE,
        NativeBorrowedLoopStep::Retire(exit) => status_for_exit(exit),
        NativeBorrowedLoopStep::Pending(error) => {
            if lender.retain_pending_output(error).is_ok() {
                STATUS_PENDING
            } else {
                STATUS_PROTOCOL_FAILURE
            }
        }
        NativeBorrowedLoopStep::AfterEffectHandoff => STATUS_AFTER_EFFECT_HANDOFF,
        NativeBorrowedLoopStep::ProtocolFailure => STATUS_PROTOCOL_FAILURE,
    }
}
