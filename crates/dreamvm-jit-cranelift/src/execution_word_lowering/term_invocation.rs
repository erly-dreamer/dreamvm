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

/// Result of one lexical ABI 3.5 invocation after its original lender ends.
#[cfg(feature = "scoped-transaction-jit")]
pub(crate) struct TransactionInvocationResult {
    pub(crate) status: u32,
    pub(crate) output: Option<dreamvm_interp::NativeTransactionOutput>,
    pub(crate) panic: Option<Box<dyn core::any::Any + Send>>,
}

#[cfg(feature = "scoped-transaction-jit")]
extern "C" fn transaction_operation<'outer, 'scope, 'dispatch, 'ctx, 'term_scope, 'plan>(
    runtime: *mut super::transaction_entry_adapter::TransactionRuntimePrefix<'outer>,
    code: *const super::transaction_entry_adapter::TransactionCodePrefix<'plan>,
    frame: *mut super::transaction_entry_adapter::TransactionFramePrefix<
        'outer,
        'scope,
        'dispatch,
        'ctx,
        'term_scope,
        'plan,
    >,
    frontier: u32,
) -> u32 {
    use dreamvm_native_code::{
        TransactionOperationPhase as Phase, TransactionOperationResult as ResultCode,
    };
    use std::sync::atomic::Ordering;
    if runtime.is_null() || code.is_null() || frame.is_null() {
        return u32::MAX;
    }
    // SAFETY: The only caller is the verified artifact-local thunk, which
    // forwards the exact live stack prefixes of the synchronous invocation.
    let (runtime, code, frame) = unsafe { (&*runtime, &*code, &mut *frame) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _caught = dreamvm_resources::CaughtDispatch::new();
        if code.plan.sites().get(frontier as usize).is_none() || frame.result_mask > 1 {
            return u32::MAX;
        }
        let Some(phase) = Phase::from_wire(frame.operation_phase) else {
            return u32::MAX;
        };
        #[cfg(test)]
        transaction_observation::operation(code.plan.fingerprint(), phase);
        if frame
            .lender
            .sync_verified_control(
                frame.source_ordinal,
                frame.reductions,
                frame.instruction_steps,
                frame.paid_phase,
            )
            .is_err()
        {
            match frame
                .lender
                .retain_framework_panic(Box::new("verified transaction control refused"))
            {
                Ok(()) => return ResultCode::Panicked as u32,
                Err(_payload) => std::process::abort(),
            }
        }
        #[cfg(test)]
        if phase == Phase::ExecuteFrontier {
            transaction_observation::panic_at_frontier(code.plan.fingerprint(), frontier);
            transaction_observation::pause_at_frontier(code.plan.fingerprint(), frontier);
        }
        let outcome = if runtime.code_epoch.load(Ordering::Acquire) != runtime.expected_epoch
            || runtime.trace_generation.load(Ordering::Acquire) != runtime.expected_trace_generation
            || runtime.debugger_attached.load(Ordering::Acquire)
        {
            Ok((ResultCode::Interrupt, frame.source_ordinal))
        } else {
            match phase {
                Phase::PrepareScalar
                    if frame.result_mask == 0 && frontier == frame.source_ordinal =>
                {
                    match frame.lender.prepare_scalar(frontier) {
                        Ok(Some(inputs)) => {
                            frame.inputs = inputs;
                            frame.input_mask = 3;
                            frame.prepared_ordinal = frontier;
                            Ok((ResultCode::Prepared, frontier))
                        }
                        Ok(None) => Ok((ResultCode::BeforeSourceDeopt, frontier)),
                        Err(error) => Err(error),
                    }
                }
                Phase::PublishPrefix if frontier == frame.source_ordinal => {
                    if frame.result_mask == 1 {
                        frame.lender.publish_scalar(frontier, frame.result)
                    } else {
                        frame.lender.publish_pure_prefix(frontier)
                    }
                }
                Phase::ExecuteFrontier => {
                    if frontier == frame.source_ordinal && frame.result_mask == 0 {
                        frame.lender.execute_frontier(frontier)
                    } else {
                        frame.lender.execute_fused_frontier(
                            frame.source_ordinal,
                            frontier,
                            (frame.result_mask == 1).then_some(frame.result),
                        )
                    }
                }
                _ => Err(dreamvm_interp::NativeLocalCallEntryRefusal::Publication),
            }
        };
        #[cfg(test)]
        let generated_scalar = frame.result_mask == 1;
        let (status, next) = match outcome {
            Ok(value) => value,
            Err(_) => (
                ResultCode::BeforeSourceDeopt,
                frame.lender.current_ordinal(),
            ),
        };
        // A fused operation returns Completed or Handoff only after its
        // selected frontier runs and the original outcome is settled.
        #[cfg(test)]
        if phase == Phase::ExecuteFrontier
            && matches!(status, ResultCode::Completed | ResultCode::Handoff)
        {
            transaction_observation::completed_frontier(
                code.plan.fingerprint(),
                code.plan.sites()[frontier as usize].kind,
            );
        }
        #[cfg(test)]
        if status == ResultCode::Pending {
            transaction_observation::panic_after_pending(code.plan.fingerprint(), frontier);
        }
        #[cfg(test)]
        if generated_scalar && status == ResultCode::Completed {
            transaction_observation::scalar_publication(code.plan.fingerprint());
        }
        #[cfg(test)]
        if status == ResultCode::Interrupt {
            transaction_observation::interrupt(code.plan.fingerprint());
        }
        let (reductions, steps, preemptible, pressure, cap) = frame.lender.slot_observations();
        frame.source_ordinal = next;
        frame.reductions = reductions;
        frame.instruction_steps = steps;
        frame.preemptible = u32::from(preemptible);
        frame.allocation_pressure = u32::from(pressure);
        frame.step_cap = cap;
        frame.result_mask = 0;
        if status == ResultCode::Completed {
            frame.input_mask = 0;
            if frame.lender.can_prepare_scalar(next) {
                match frame.lender.prepare_scalar(next) {
                    Ok(Some(inputs)) => {
                        frame.inputs = inputs;
                        frame.input_mask = 3;
                        frame.prepared_ordinal = next;
                    }
                    Ok(None) | Err(_) => return ResultCode::BeforeSourceDeopt as u32,
                }
            }
        }
        status as u32
    }));
    match result {
        Ok(status) => status,
        Err(payload) => match frame.lender.retain_framework_panic(payload) {
            Ok(()) => ResultCode::Panicked as u32,
            Err(_payload) => std::process::abort(),
        },
    }
}

/// Invoke only the proof-qualified text held by the exact generation binding.
#[cfg(feature = "scoped-transaction-jit")]
pub(crate) fn invoke_transaction<'scope, 'dispatch, 'ctx, 'term_scope, 'plan>(
    entry: crate::safe_artifact_loader::QualifiedTransactionEntry<'_>,
    plan: &'plan dreamvm_native_statepoint::TransactionPlan,
    mut scope: dreamvm_interp::NativeTransactionInvocationScope<
        'scope,
        'dispatch,
        'ctx,
        'term_scope,
        'plan,
    >,
    ordinal: u32,
) -> TransactionInvocationResult {
    use super::transaction_entry_adapter::{
        TransactionCodePrefix, TransactionFramePrefix, TransactionRuntimePrefix,
    };
    use dreamvm_native_code::{
        AbiHeader, AbiKind, AbiLayout, AbiVersion, TransactionOperationResult as ResultCode,
    };
    use std::sync::atomic::Ordering;
    let Some((trace_ptr, expected_trace, debugger_ptr)) = scope.trace_observations() else {
        let (output, panic) = scope.into_output();
        return TransactionInvocationResult {
            status: 9,
            output,
            panic,
        };
    };
    if trace_ptr.is_null() || debugger_ptr.is_null() {
        let (output, panic) = scope.into_output();
        return TransactionInvocationResult {
            status: 9,
            output,
            panic,
        };
    }
    // SAFETY: The dispatcher lender retains the original VM registry for this
    // synchronous call; both atomics are borrowed from that live registry.
    let (trace, debugger) = unsafe { (&*trace_ptr, &*debugger_ptr) };
    let epoch = scope.code_epoch();
    let expected_epoch = epoch.load(Ordering::Acquire);
    let (reductions, steps, preemptible, pressure, cap) = scope.slot_observations();
    let mut runtime = TransactionRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 5),
            AbiLayout::of::<TransactionRuntimePrefix<'_>>(),
        ),
        operation: transaction_operation,
        code_epoch: epoch,
        trace_generation: trace,
        debugger_attached: debugger,
        expected_epoch,
        expected_trace_generation: expected_trace,
    };
    let code = TransactionCodePrefix {
        header: AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(3, 5),
            AbiLayout::of::<TransactionCodePrefix<'_>>(),
        ),
        plan,
    };
    let status = {
        let mut frame = TransactionFramePrefix {
            header: AbiHeader::new(
                AbiKind::NATIVE_FRAME,
                AbiVersion::new(3, 5),
                AbiLayout::of::<TransactionFramePrefix<'_, '_, '_, '_, '_, '_>>(),
            ),
            lender: &mut scope,
            inputs: [0; 2],
            result: 0,
            source_ordinal: ordinal,
            prefix_ordinal: ordinal,
            paid_phase: 0,
            operation_phase: 0,
            reductions,
            instruction_steps: steps,
            input_mask: 0,
            prepared_ordinal: ordinal,
            result_mask: 0,
            preemptible: u32::from(preemptible),
            allocation_pressure: u32::from(pressure),
            step_cap: cap,
        };
        // SAFETY: The entry extent belongs to the verified closed object and
        // exact generation binding; its ABI consumes only these live prefixes.
        let status = unsafe {
            let entry: unsafe extern "C" fn(
                *mut TransactionRuntimePrefix<'_>,
                *const TransactionCodePrefix<'_>,
                *mut TransactionFramePrefix<'_, '_, '_, '_, '_, '_>,
            ) -> u32 = core::mem::transmute(entry.as_ptr());
            entry(&mut runtime, &code, &mut frame)
        };
        #[cfg(test)]
        transaction_observation::observe_steps(plan.fingerprint(), frame.instruction_steps);
        if matches!(status, x if x == ResultCode::BeforeSourceDeopt as u32 || x == ResultCode::Yield as u32 || x == ResultCode::Interrupt as u32)
            && frame
                .lender
                .sync_verified_control(
                    frame.source_ordinal,
                    frame.reductions,
                    frame.instruction_steps,
                    frame.paid_phase,
                )
                .is_err()
        {
            u32::MAX
        } else {
            status
        }
    };
    #[cfg(test)]
    if status != 9 && status != u32::MAX {
        transaction_observation::entry(plan.fingerprint());
    }
    let (output, panic) = scope.into_output();
    TransactionInvocationResult {
        status,
        output,
        panic,
    }
}

#[cfg(all(test, feature = "scoped-transaction-jit"))]
pub(crate) mod transaction_observation {
    use dreamvm_native_code::TransactionOperationPhase;
    use std::cell::RefCell;
    use std::collections::BTreeMap;

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct Counts {
        pub(crate) entries: u64,
        pub(crate) preparations: u64,
        pub(crate) publications: u64,
        pub(crate) frontiers: u64,
        pub(crate) returns: u64,
        pub(crate) removed_messages: u64,
        pub(crate) scalar_publications: u64,
        pub(crate) interrupts: u64,
        pub(crate) max_steps: u32,
    }
    struct FrontierPause {
        plan: [u8; 32],
        ordinal: u32,
        arrived: std::sync::mpsc::SyncSender<()>,
        updated: std::sync::mpsc::Receiver<Result<(), String>>,
    }
    struct FrontierPanic {
        plan: [u8; 32],
        ordinal: u32,
        payload: Box<dyn core::any::Any + Send>,
    }
    thread_local! {
        static REFUSE_ENTRY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        static COUNTS: RefCell<BTreeMap<[u8; 32], Counts>> = const { RefCell::new(BTreeMap::new()) };
        static COMPLETED_ENTRIES: RefCell<BTreeMap<([u8; 32], u32), u64>> = const { RefCell::new(BTreeMap::new()) };
        static SCHEDULED_ENTRIES: RefCell<BTreeMap<([u8; 32], u32), u64>> = const { RefCell::new(BTreeMap::new()) };
        static FRONTIER_PAUSE: RefCell<Option<FrontierPause>> = const { RefCell::new(None) };
        static FRONTIER_PANIC: RefCell<Option<FrontierPanic>> = const { RefCell::new(None) };
        static PENDING_PANIC: RefCell<Option<FrontierPanic>> = const { RefCell::new(None) };
        static DISPLACED_PENDING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }
    pub(crate) fn record_displaced_pending() {
        DISPLACED_PENDING.with(|count| count.set(count.get() + 1));
    }
    pub(crate) fn displaced_pending() -> u32 {
        DISPLACED_PENDING.with(std::cell::Cell::get)
    }
    pub(crate) fn panic_after_pending_once(
        plan: [u8; 32],
        ordinal: u32,
        payload: Box<dyn core::any::Any + Send>,
    ) {
        PENDING_PANIC.with(|slot| {
            *slot.borrow_mut() = Some(FrontierPanic {
                plan,
                ordinal,
                payload,
            })
        });
    }
    pub(crate) fn pending_panic_is_armed() -> bool {
        PENDING_PANIC.with(|slot| slot.borrow().is_some())
    }
    pub(super) fn panic_after_pending(plan: &[u8; 32], ordinal: u32) {
        let panic = PENDING_PANIC.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|panic| &panic.plan == plan && panic.ordinal == ordinal)
            {
                slot.take()
            } else {
                None
            }
        });
        if let Some(panic) = panic {
            std::panic::resume_unwind(panic.payload);
        }
    }
    pub(crate) fn panic_on_frontier(
        plan: [u8; 32],
        ordinal: u32,
        payload: Box<dyn core::any::Any + Send>,
    ) {
        FRONTIER_PANIC.with(|slot| {
            *slot.borrow_mut() = Some(FrontierPanic {
                plan,
                ordinal,
                payload,
            })
        });
    }
    pub(crate) fn panic_frontier_is_armed() -> bool {
        FRONTIER_PANIC.with(|slot| slot.borrow().is_some())
    }
    pub(super) fn panic_at_frontier(plan: &[u8; 32], ordinal: u32) {
        let panic = FRONTIER_PANIC.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|panic| &panic.plan == plan && panic.ordinal == ordinal)
            {
                slot.take()
            } else {
                None
            }
        });
        if let Some(panic) = panic {
            std::panic::resume_unwind(panic.payload);
        }
    }
    pub(crate) fn pause_on_frontier(
        plan: [u8; 32],
        ordinal: u32,
        arrived: std::sync::mpsc::SyncSender<()>,
        updated: std::sync::mpsc::Receiver<Result<(), String>>,
    ) {
        FRONTIER_PAUSE.with(|slot| {
            *slot.borrow_mut() = Some(FrontierPause {
                plan,
                ordinal,
                arrived,
                updated,
            })
        });
    }
    pub(super) fn pause_at_frontier(plan: &[u8; 32], ordinal: u32) {
        let pause = FRONTIER_PAUSE.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot
                .as_ref()
                .is_some_and(|pause| &pause.plan == plan && pause.ordinal == ordinal)
            {
                slot.take()
            } else {
                None
            }
        });
        if let Some(pause) = pause {
            pause
                .arrived
                .send(())
                .expect("frontier observer remains available");
            match pause
                .updated
                .recv_timeout(std::time::Duration::from_secs(5))
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => panic!("frontier observer update failed: {error}"),
                Err(error) => panic!("frontier observer update timed out: {error}"),
            }
        }
    }
    /// Refuse the next ready, generation-bound entry before the lender mutates state.
    pub(crate) fn refuse_entry_once() {
        REFUSE_ENTRY.set(true);
    }

    pub(crate) fn take_entry_refusal() -> bool {
        REFUSE_ENTRY.replace(false)
    }

    pub(crate) fn clear() {
        DISPLACED_PENDING.with(|count| count.set(0));
        COUNTS.with(|counts| counts.borrow_mut().clear());
        COMPLETED_ENTRIES.with(|counts| counts.borrow_mut().clear());
        SCHEDULED_ENTRIES.with(|counts| counts.borrow_mut().clear());
    }
    pub(crate) fn completed_entries() -> BTreeMap<([u8; 32], u32), u64> {
        COMPLETED_ENTRIES.with(|counts| counts.borrow().clone())
    }
    pub(crate) fn completed_entry(plan: &[u8; 32], ordinal: u32) {
        COMPLETED_ENTRIES.with(|counts| {
            *counts.borrow_mut().entry((*plan, ordinal)).or_default() += 1;
        });
    }
    pub(crate) fn scheduled_entries() -> BTreeMap<([u8; 32], u32), u64> {
        SCHEDULED_ENTRIES.with(|counts| counts.borrow().clone())
    }
    pub(crate) fn scheduled_entry(plan: &[u8; 32], ordinal: u32) {
        SCHEDULED_ENTRIES.with(|counts| {
            *counts.borrow_mut().entry((*plan, ordinal)).or_default() += 1;
        });
    }
    pub(crate) fn snapshot() -> BTreeMap<[u8; 32], Counts> {
        COUNTS.with(|counts| counts.borrow().clone())
    }
    pub(super) fn entry(plan: &[u8; 32]) {
        COUNTS.with(|counts| counts.borrow_mut().entry(*plan).or_default().entries += 1);
    }
    pub(super) fn completed_frontier(
        plan: &[u8; 32],
        kind: dreamvm_native_statepoint::TransactionSiteKind,
    ) {
        use dreamvm_native_statepoint::{TransactionFrontier as Frontier, TransactionSiteKind};
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            let counts = counts.entry(*plan).or_default();
            match kind {
                TransactionSiteKind::Frontier(Frontier::Return) => counts.returns += 1,
                TransactionSiteKind::Frontier(Frontier::RemoveMessage) => {
                    counts.removed_messages += 1
                }
                _ => {}
            }
        });
    }
    pub(super) fn scalar_publication(plan: &[u8; 32]) {
        COUNTS.with(|counts| {
            counts
                .borrow_mut()
                .entry(*plan)
                .or_default()
                .scalar_publications += 1
        });
    }
    pub(super) fn interrupt(plan: &[u8; 32]) {
        COUNTS.with(|counts| counts.borrow_mut().entry(*plan).or_default().interrupts += 1);
    }
    pub(super) fn observe_steps(plan: &[u8; 32], steps: u32) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            let counts = counts.entry(*plan).or_default();
            counts.max_steps = counts.max_steps.max(steps);
        });
    }
    pub(super) fn operation(plan: &[u8; 32], phase: TransactionOperationPhase) {
        COUNTS.with(|counts| {
            let mut counts = counts.borrow_mut();
            let counts = counts.entry(*plan).or_default();
            match phase {
                TransactionOperationPhase::PrepareScalar => counts.preparations += 1,
                TransactionOperationPhase::PublishPrefix => counts.publications += 1,
                TransactionOperationPhase::ExecuteFrontier => counts.frontiers += 1,
            }
        });
    }
}
