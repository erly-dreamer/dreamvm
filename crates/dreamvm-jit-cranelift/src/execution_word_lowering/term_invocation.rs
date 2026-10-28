//! Private ABI3 invocation under one original scoped term lender.
#[cfg(feature = "scoped-term-control-jit")]
use super::term_entry_adapter::*;
#[cfg(feature = "scoped-term-control-jit")]
use dreamvm_interp::{NativeTermControlInvocationEscape, NativeTermControlStep};
#[cfg(feature = "scoped-term-control-jit")]
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion};
#[cfg(feature = "scoped-term-control-jit")]
use dreamvm_native_statepoint::{TermControlFlow, TermControlPlan};
#[cfg(feature = "scoped-term-control-jit")]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(feature = "scoped-term-control-jit")]
pub(crate) struct TermInvocationResult {
    pub(crate) status: u32,
    pub(crate) resume_ip: Option<usize>,
    pub(crate) output: Option<NativeTermControlInvocationEscape>,
}

#[cfg(feature = "scoped-term-control-jit")]
extern "C" fn operation<'outer, 'services, 'scope, 'loan, 'heap, 'dispatch, 'term_scope, 'plan>(
    runtime: *mut TermRuntimePrefix<'outer>,
    code: *const TermCodePrefix<'plan>,
    frame: *mut TermFramePrefix<
        'outer,
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'term_scope,
        'plan,
    >,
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
        match operation {
            dreamvm_native_statepoint::TermControlOperation::CallExt => match &invoked {
                Ok(Ok(NativeTermControlStep::Success { ordinal })) if Some(*ordinal) == success => {
                    test_observation::record_call_ext_completed(debit);
                }
                Ok(Ok(
                    NativeTermControlStep::AfterEffectHandoff | NativeTermControlStep::Pending,
                )) => {
                    test_observation::record_call_ext_handoff(debit);
                }
                Ok(Ok(NativeTermControlStep::Yield))
                    if frame.lender.paid_source_for_runtime_observation()
                        == Some((site.source, debit)) =>
                {
                    test_observation::record_call_ext_paid_yield(debit);
                }
                _ => {}
            },
            dreamvm_native_statepoint::TermControlOperation::Allocate
            | dreamvm_native_statepoint::TermControlOperation::Deallocate
            | dreamvm_native_statepoint::TermControlOperation::Trim
            | dreamvm_native_statepoint::TermControlOperation::IsInteger
            | dreamvm_native_statepoint::TermControlOperation::IsGe
            | dreamvm_native_statepoint::TermControlOperation::GcBif2
            | dreamvm_native_statepoint::TermControlOperation::CallOnly => match &invoked {
                Ok(Ok(NativeTermControlStep::Success { ordinal })) if Some(*ordinal) == success => {
                    test_observation::record_dispatcher_operation_completed(debit);
                }
                Ok(Ok(NativeTermControlStep::AfterEffectHandoff)) => {
                    test_observation::record_dispatcher_operation_handoff(debit);
                }
                _ => {}
            },
            _ => {}
        }
    }
    #[cfg(test)]
    if let TermControlFlow::Operation { operation, .. } = site.flow
        && matches!(
            &invoked,
            Ok(Ok(
                NativeTermControlStep::Success { .. } | NativeTermControlStep::Pending
            ))
        )
    {
        test_observation::record_mailbox_operation(operation);
    }
    match invoked {
        Ok(Ok(NativeTermControlStep::Success { ordinal: target })) => {
            match code.packet.selection_outcome(ordinal, target) {
                Some(outcome) => outcome,
                None if Some(target) == success => 0,
                None => 3,
            }
        }
        Ok(Ok(NativeTermControlStep::BranchFailure { ordinal })) if Some(ordinal) == failure => 1,
        Ok(Ok(NativeTermControlStep::Return))
            if is_operation
                && matches!(
                    site.flow,
                    TermControlFlow::Operation {
                        operation: dreamvm_native_statepoint::TermControlOperation::Return,
                        ..
                    }
                ) =>
        {
            0
        }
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

/// Invoke only text borrowed from the exact selected artifact and binding.
/// All compound values remain in the original interpreter banks and holders.
#[allow(
    clippy::too_many_arguments,
    reason = "retain the original scoped ABI lifetime extents"
)]
#[cfg(feature = "scoped-term-control-jit")]
pub(crate) fn invoke<'services, 'scope, 'loan, 'heap, 'dispatch, 'term_scope, 'plan>(
    text: Option<&crate::safe_artifact_loader::TextArtifact>,
    packet: &'plan TermControlPlan,
    scope: &mut dreamvm_interp::NativeTermControlInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'dispatch,
        'term_scope,
        'plan,
    >,
) -> TermInvocationResult {
    let Some(source_ordinal) = scope.source_ordinal() else {
        return TermInvocationResult {
            status: 7,
            resume_ip: None,
            output: scope.take_output(),
        };
    };
    let entry = text.and_then(|text| text.qualified_term_entry(packet));
    if entry.is_none() || !scope.matches_plan(packet) {
        return TermInvocationResult {
            status: 7,
            resume_ip: None,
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
            AbiLayout::of::<TermFramePrefix<'_, '_, '_, '_, '_, '_, '_, '_>>(),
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
            *mut TermFramePrefix<'_, '_, '_, '_, '_, '_, '_, '_>,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&mut runtime, &code, &mut frame)
    };
    let resume_ip = (status == 5)
        .then(|| {
            frame
                .lender
                .source_ordinal()
                .map(|ordinal| packet.sites()[ordinal as usize].source.offset.index())
        })
        .flatten();
    let output = frame.lender.take_output();
    TermInvocationResult {
        status,
        resume_ip,
        output,
    }
}

#[cfg(all(test, feature = "scoped-term-control-jit"))]
pub(crate) mod test_observation {
    use std::cell::Cell;

    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct Counts {
        pub(crate) sends: u64,
        pub(crate) receive_waits: u64,
        pub(crate) removed_messages: u64,
        pub(crate) call_ext_completed: u64,
        pub(crate) call_ext_handoffs: u64,
        pub(crate) call_ext_opcode_debits: u64,
        pub(crate) call_ext_paid_yields: u64,
        pub(crate) call_ext_paid_yield_debits: u64,
        pub(crate) dispatcher_operations_completed: u64,
        pub(crate) dispatcher_operation_handoffs: u64,
        pub(crate) dispatcher_operation_opcode_debits: u64,
    }

    std::thread_local! {
        static COUNTS: Cell<Counts> = const { Cell::new(Counts {
            sends: 0,
            receive_waits: 0,
            removed_messages: 0,
            call_ext_completed: 0,
            call_ext_handoffs: 0,
            call_ext_opcode_debits: 0,
            call_ext_paid_yields: 0,
            call_ext_paid_yield_debits: 0,
            dispatcher_operations_completed: 0,
            dispatcher_operation_handoffs: 0,
            dispatcher_operation_opcode_debits: 0,
        }) };
    }

    pub(crate) fn begin() {
        COUNTS.set(Counts::default());
    }

    pub(crate) fn snapshot() -> Counts {
        COUNTS.get()
    }

    pub(super) fn record_mailbox_operation(
        operation: dreamvm_native_statepoint::TermControlOperation,
    ) {
        use dreamvm_native_statepoint::TermControlOperation as Operation;
        let mut counts = COUNTS.get();
        match operation {
            Operation::Send => counts.sends += 1,
            Operation::Wait => counts.receive_waits += 1,
            Operation::RemoveMessage => counts.removed_messages += 1,
            _ => return,
        }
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

    pub(super) fn record_call_ext_paid_yield(debit: u32) {
        let mut counts = COUNTS.get();
        counts.call_ext_paid_yields += 1;
        counts.call_ext_paid_yield_debits += u64::from(debit);
        COUNTS.set(counts);
    }

    pub(super) fn record_dispatcher_operation_completed(debit: u32) {
        COUNTS.set(Counts {
            dispatcher_operations_completed: COUNTS
                .get()
                .dispatcher_operations_completed
                .saturating_add(1),
            dispatcher_operation_opcode_debits: COUNTS
                .get()
                .dispatcher_operation_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }

    pub(super) fn record_dispatcher_operation_handoff(debit: u32) {
        COUNTS.set(Counts {
            dispatcher_operation_handoffs: COUNTS
                .get()
                .dispatcher_operation_handoffs
                .saturating_add(1),
            dispatcher_operation_opcode_debits: COUNTS
                .get()
                .dispatcher_operation_opcode_debits
                .saturating_add(u64::from(debit)),
            ..COUNTS.get()
        });
    }
}
