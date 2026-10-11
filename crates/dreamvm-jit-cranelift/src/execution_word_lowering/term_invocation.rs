//! Private ABI3 invocation under one original scoped term lender.
use super::term_entry_adapter::*;
use dreamvm_interp::{NativeTermControlInvocationEscape, NativeTermControlStep};
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion};
use dreamvm_native_statepoint::{TermControlFlow, TermControlPlan};
use std::panic::{AssertUnwindSafe, catch_unwind};

pub(crate) struct TermInvocationResult {
    pub(crate) status: u32,
    pub(crate) output: Option<NativeTermControlInvocationEscape>,
}

extern "C" fn operation<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    runtime: *mut TermRuntimePrefix<'outer>,
    code: *const TermCodePrefix<'plan>,
    frame: *mut TermFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>,
    ordinal: u32,
    debit: u32,
    poll: u32,
) -> u32 {
    if runtime.is_null() || code.is_null() || frame.is_null() || poll > 1 {
        return 3;
    }
    // SAFETY: The private entry receives these exact stack prefixes from
    // invoke below. Their original lenders stay live for the synchronous call.
    // Generated code passes handles unchanged through the closed thunk.
    let (code, frame) = unsafe { (&*code, &mut *frame) };
    if !frame.lender.matches_plan(code.packet) {
        return 3;
    }
    let Some(site) = code.packet.sites().get(ordinal as usize) else {
        return 3;
    };
    let (success, failure, is_operation) = match site.flow {
        TermControlFlow::Operation {
            success, failure, ..
        } => (success, failure, true),
        TermControlFlow::BeforeInstructionEscape => (None, None, false),
        TermControlFlow::Direct(_) => return 3,
    };
    let success = code
        .packet
        .read_span(ordinal)
        .map_or(success, |span| Some(span.terminal_success));
    // A panic never crosses FFI and never discards original pending control.
    // The outer one-shot take_output still carries any seated request.
    let _caught = dreamvm_resources::CaughtDispatch::new();
    let invoked = catch_unwind(AssertUnwindSafe(|| {
        frame.lender.invoke(ordinal, debit, poll == 1)
    }));
    #[cfg(test)]
    if let TermControlFlow::Operation { operation, .. } = site.flow {
        let operation_tag = match operation {
            dreamvm_native_statepoint::TermControlOperation::CallExt => {
                test_observation::OperationKind::CallExt
            }
            dreamvm_native_statepoint::TermControlOperation::AllocateZero => {
                test_observation::OperationKind::AllocateZero
            }
            dreamvm_native_statepoint::TermControlOperation::DeallocateZero => {
                test_observation::OperationKind::DeallocateZero
            }
            _ => test_observation::OperationKind::Other,
        };
        let outcome_tag = match &invoked {
            Ok(Ok(NativeTermControlStep::Success { .. })) => {
                test_observation::OperationOutcome::Success
            }
            Ok(Ok(NativeTermControlStep::BranchFailure { .. })) => {
                test_observation::OperationOutcome::BranchFailure
            }
            Ok(Ok(NativeTermControlStep::Pending)) => test_observation::OperationOutcome::Pending,
            Ok(Ok(NativeTermControlStep::Terminal)) => test_observation::OperationOutcome::Terminal,
            Ok(Ok(NativeTermControlStep::RepeatOriginalOpcode)) => {
                test_observation::OperationOutcome::RepeatOriginalOpcode
            }
            Ok(Ok(NativeTermControlStep::Return)) => test_observation::OperationOutcome::Return,
            Ok(Ok(NativeTermControlStep::Yield)) => test_observation::OperationOutcome::Yield,
            Ok(Ok(NativeTermControlStep::Interrupt)) => {
                test_observation::OperationOutcome::Interrupt
            }
            Ok(Ok(NativeTermControlStep::BeforeInstructionDeopt)) => {
                test_observation::OperationOutcome::BeforeInstructionDeopt
            }
            Ok(Ok(NativeTermControlStep::AfterEffectHandoff)) => {
                test_observation::OperationOutcome::AfterEffectHandoff
            }
            Ok(Err(dreamvm_interp::NativeLocalCallEntryRefusal::Stale)) => {
                test_observation::OperationOutcome::RefusedStale
            }
            Ok(Err(dreamvm_interp::NativeLocalCallEntryRefusal::Slot)) => {
                test_observation::OperationOutcome::RefusedSlot
            }
            Ok(Err(dreamvm_interp::NativeLocalCallEntryRefusal::Allocation)) => {
                test_observation::OperationOutcome::RefusedAllocation
            }
            Ok(Err(dreamvm_interp::NativeLocalCallEntryRefusal::Publication)) => {
                test_observation::OperationOutcome::RefusedPublication
            }
            Err(_) => test_observation::OperationOutcome::Panicked,
        };
        test_observation::record_first_operation(ordinal, operation_tag, outcome_tag);
        test_observation::record_last_operation(ordinal, operation_tag, outcome_tag);
        match operation {
            dreamvm_native_statepoint::TermControlOperation::CallExt => match &invoked {
                Ok(Ok(NativeTermControlStep::Success { ordinal })) if Some(*ordinal) == success => {
                    test_observation::record_call_ext_completed(debit);
                }
                Ok(Ok(NativeTermControlStep::AfterEffectHandoff)) => {
                    test_observation::record_call_ext_handoff(debit);
                }
                _ => {}
            },
            dreamvm_native_statepoint::TermControlOperation::AllocateZero
            | dreamvm_native_statepoint::TermControlOperation::DeallocateZero => match &invoked {
                Ok(Ok(NativeTermControlStep::Success { ordinal })) if Some(*ordinal) == success => {
                    test_observation::record_zero_frame_completed(debit);
                }
                Ok(Ok(NativeTermControlStep::AfterEffectHandoff)) => {
                    test_observation::record_zero_frame_handoff(debit);
                }
                _ => {}
            },
            _ => {}
        }
    }
    match invoked {
        Ok(Ok(NativeTermControlStep::Success { ordinal })) if Some(ordinal) == success => 0,
        Ok(Ok(NativeTermControlStep::BranchFailure { ordinal })) if Some(ordinal) == failure => 1,
        Ok(Ok(NativeTermControlStep::Return)) if is_operation && success.is_none() => 0,
        Ok(Ok(NativeTermControlStep::Pending)) => 2,
        Ok(Ok(NativeTermControlStep::Terminal)) => 3,
        Ok(Ok(NativeTermControlStep::RepeatOriginalOpcode)) => 4,
        Ok(Ok(NativeTermControlStep::Yield)) => 5,
        Ok(Ok(NativeTermControlStep::Interrupt)) => 6,
        Ok(Ok(NativeTermControlStep::BeforeInstructionDeopt)) => 7,
        Ok(Ok(NativeTermControlStep::AfterEffectHandoff)) => 8,
        Err(payload) => {
            match frame.lender.retain_framework_panic(payload) {
                Ok(()) => 3,
                // The closed body stops after the first terminal helper. A
                // second panic escrow would violate that framework invariant.
                Err(_unchanged_payload) => std::process::abort(),
            }
        }
        _ => 3,
    }
}

#[cfg(test)]
pub(crate) mod test_observation {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum OperationKind {
        CallExt,
        AllocateZero,
        DeallocateZero,
        Other,
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum OperationOutcome {
        Success,
        BranchFailure,
        Pending,
        Terminal,
        RepeatOriginalOpcode,
        Return,
        Yield,
        Interrupt,
        BeforeInstructionDeopt,
        AfterEffectHandoff,
        RefusedStale,
        RefusedSlot,
        RefusedAllocation,
        RefusedPublication,
        Panicked,
    }

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Counts {
        pub(crate) call_ext_completed: u64,
        pub(crate) call_ext_handoffs: u64,
        pub(crate) call_ext_opcode_debits: u64,
        pub(crate) zero_frame_completed: u64,
        pub(crate) zero_frame_handoffs: u64,
        pub(crate) zero_frame_opcode_debits: u64,
        pub(crate) first_operation: Option<(u32, OperationKind, OperationOutcome)>,
        pub(crate) last_operation: Option<(u32, OperationKind, OperationOutcome)>,
    }

    std::thread_local! {
        static COUNTS: Cell<Counts> = const { Cell::new(Counts {
            call_ext_completed: 0,
            call_ext_handoffs: 0,
            call_ext_opcode_debits: 0,
            zero_frame_completed: 0,
            zero_frame_handoffs: 0,
            zero_frame_opcode_debits: 0,
            first_operation: None,
            last_operation: None,
        }) };
    }

    pub(crate) fn begin() {
        COUNTS.set(Counts::default());
    }

    pub(crate) fn snapshot() -> Counts {
        COUNTS.get()
    }

    /// Preserve the first source-bound operation result for an activation law.
    pub(super) fn record_first_operation(
        ordinal: u32,
        operation: OperationKind,
        outcome: OperationOutcome,
    ) {
        let mut counts = COUNTS.get();
        if counts.first_operation.is_none() {
            counts.first_operation = Some((ordinal, operation, outcome));
            COUNTS.set(counts);
        }
    }

    /// Preserve the latest source-bound operation result at an invocation exit.
    pub(super) fn record_last_operation(
        ordinal: u32,
        operation: OperationKind,
        outcome: OperationOutcome,
    ) {
        let mut counts = COUNTS.get();
        counts.last_operation = Some((ordinal, operation, outcome));
        COUNTS.set(counts);
    }

    pub(super) fn record_call_ext_completed(debit: u32) {
        COUNTS.set(Counts {
            call_ext_completed: COUNTS.get().call_ext_completed.saturating_add(1),
            call_ext_handoffs: COUNTS.get().call_ext_handoffs,
            call_ext_opcode_debits: COUNTS
                .get()
                .call_ext_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }

    pub(super) fn record_call_ext_handoff(debit: u32) {
        COUNTS.set(Counts {
            call_ext_completed: COUNTS.get().call_ext_completed,
            call_ext_handoffs: COUNTS.get().call_ext_handoffs.saturating_add(1),
            call_ext_opcode_debits: COUNTS
                .get()
                .call_ext_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }

    pub(super) fn record_zero_frame_completed(debit: u32) {
        COUNTS.set(Counts {
            zero_frame_completed: COUNTS.get().zero_frame_completed.saturating_add(1),
            zero_frame_opcode_debits: COUNTS
                .get()
                .zero_frame_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }

    pub(super) fn record_zero_frame_handoff(debit: u32) {
        COUNTS.set(Counts {
            zero_frame_handoffs: COUNTS.get().zero_frame_handoffs.saturating_add(1),
            zero_frame_opcode_debits: COUNTS
                .get()
                .zero_frame_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }
}

/// Invoke only text borrowed from the exact selected artifact and binding.
/// All compound values remain in the original interpreter banks and holders.
#[allow(
    clippy::too_many_arguments,
    reason = "retain the original scoped ABI lifetime extents"
)]
pub(crate) fn invoke<'services, 'scope, 'loan, 'heap, 'dispatch, 'plan>(
    text: Option<&crate::safe_artifact_loader::TextArtifact>,
    packet: &'plan TermControlPlan,
    scope: &mut dreamvm_interp::NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'plan,
        dreamvm_interp::LatencyPolicy,
    >,
) -> TermInvocationResult {
    let Some(source_ordinal) = scope.source_ordinal() else {
        return TermInvocationResult {
            status: 7,
            output: scope.take_output(),
        };
    };
    let entry = text.and_then(|text| text.qualified_term_entry(packet));
    if entry.is_none() || !scope.matches_plan(packet) {
        return TermInvocationResult {
            status: 7,
            output: scope.take_output(),
        };
    }
    let entry = entry.expect("qualified selected term entry");
    let epoch = scope.code_epoch();
    let mut runtime = TermRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 0),
            AbiLayout::of::<TermRuntimePrefix<'_>>(),
        ),
        operation,
        interrupt: epoch,
    };
    let code = TermCodePrefix {
        header: AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(3, 0),
            AbiLayout::of::<TermCodePrefix<'_>>(),
        ),
        packet,
    };
    let mut frame = TermFramePrefix {
        header: AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            AbiVersion::new(3, 0),
            AbiLayout::of::<TermFramePrefix<'_, '_, '_, '_, '_, '_, '_>>(),
        ),
        lender: scope,
        source_ordinal,
    };
    // SAFETY: The caller lends an RX entry from its exact selected artifact
    // under its retained binding. The header-qualified closed ABI3 entry and
    // body consume only these live stack prefixes for this synchronous call.
    let status = unsafe {
        let entry: unsafe extern "C" fn(
            *mut TermRuntimePrefix<'_>,
            *const TermCodePrefix<'_>,
            *mut TermFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&mut runtime, &code, &mut frame)
    };
    let output = frame.lender.take_output();
    TermInvocationResult { status, output }
}
