//! Private ABI 3.1 invocation under one original counter-loop lender.

use super::counter_loop_entry_adapter::*;
use dreamvm_interp::{NativeCounterLoopOutcome, NativeCounterLoopStep};
use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion};
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(test)]
std::thread_local! {
    static GENERATED_COUNTER_LOOP_ENTRIES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COMMITTED_COUNTER_CALLS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COUNTER_CALL_ATTEMPTS: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
    static COMPLETED_COUNTER_BACKEDGES: std::cell::Cell<u64> = const {
        std::cell::Cell::new(0)
    };
}

#[cfg(test)]
pub(crate) fn reset_generated_counter_loop_entries() {
    GENERATED_COUNTER_LOOP_ENTRIES.set(0);
    COMMITTED_COUNTER_CALLS.set(0);
    COUNTER_CALL_ATTEMPTS.set(0);
    COMPLETED_COUNTER_BACKEDGES.set(0);
}

#[cfg(test)]
pub(crate) fn generated_counter_loop_entries() -> u64 {
    GENERATED_COUNTER_LOOP_ENTRIES.get()
}

#[cfg(test)]
pub(crate) fn committed_counter_loop_calls() -> u64 {
    COMMITTED_COUNTER_CALLS.get()
}

#[cfg(test)]
pub(crate) fn counter_loop_call_attempts() -> u64 {
    COUNTER_CALL_ATTEMPTS.get()
}

#[cfg(test)]
pub(crate) fn completed_counter_loop_backedges() -> u64 {
    COMPLETED_COUNTER_BACKEDGES.get()
}

pub(crate) struct CounterLoopInvocationResult {
    pub(crate) status: u32,
    pub(crate) outcome: Option<NativeCounterLoopOutcome>,
    pub(crate) panic: Option<Box<dyn core::any::Any + Send>>,
}

extern "C" fn operation<'outer, 'services, 'scope, 'loan, 'heap, 'plan, 'table>(
    runtime: *mut CounterLoopRuntimePrefix<'outer>,
    code: *const CounterLoopCodePrefix<'plan>,
    frame: *mut CounterLoopFramePrefix<'outer, 'services, 'scope, 'loan, 'heap, 'plan, 'table>,
    ordinal: u32,
) -> u32 {
    if runtime.is_null() || code.is_null() || frame.is_null() {
        return NativeCounterLoopStep::Invalid as u32;
    }
    // SAFETY: The only exported entry builds these exact stack prefixes and
    // synchronously enters the closed local body. Its original scope, plan,
    // loaded BIF table, and epoch remain borrowed throughout this call.
    let (runtime, code, frame) = unsafe { (&mut *runtime, &*code, &mut *frame) };
    if !core::ptr::eq(runtime.interrupt, frame.lender.code_epoch())
        || !frame
            .lender
            .matches_plan(code.packet.plan, *code.packet.bif)
    {
        return NativeCounterLoopStep::Invalid as u32;
    }

    let _caught = dreamvm_resources::CaughtDispatch::new();
    #[cfg(test)]
    if ordinal == 1 {
        COUNTER_CALL_ATTEMPTS.set(COUNTER_CALL_ATTEMPTS.get().saturating_add(1));
    }
    match catch_unwind(AssertUnwindSafe(|| match ordinal {
        0 => Some(frame.lender.prepare_iteration()),
        1 => Some(frame.lender.counter_call()),
        2 => Some(frame.lender.finish_iteration()),
        _ => None,
    })) {
        Ok(Some(Ok(step))) => {
            #[cfg(test)]
            if ordinal == 1 && step == NativeCounterLoopStep::Continue {
                COMMITTED_COUNTER_CALLS.set(COMMITTED_COUNTER_CALLS.get().saturating_add(1));
            }
            #[cfg(test)]
            if ordinal == 2 && step == NativeCounterLoopStep::Continue {
                COMPLETED_COUNTER_BACKEDGES
                    .set(COMPLETED_COUNTER_BACKEDGES.get().saturating_add(1));
            }
            step as u32
        }
        Ok(Some(Err(_))) | Ok(None) => NativeCounterLoopStep::Invalid as u32,
        Err(payload) => {
            frame.lender.capture_panic(payload);
            NativeCounterLoopStep::Invalid as u32
        }
    }
}

/// Invoke only text borrowed from the exact selected artifact and binding.
/// All terms and mutable process roots stay inside the original lender.
pub(crate) fn invoke<'services, 'scope, 'loan, 'heap, 'plan, 'table>(
    text: Option<&crate::safe_artifact_loader::TextArtifact>,
    packet: &'plan crate::compiler::counter_loop_text_provider::CounterLoopArtifactPacket,
    scope: &mut dreamvm_interp::NativeCounterLoopInvocationScope<
        'services,
        'scope,
        'loan,
        'heap,
        'plan,
        'table,
        dreamvm_interp::LatencyPolicy,
    >,
) -> u32 {
    let entry = text.and_then(|text| text.qualified_counter_loop_entry(packet));
    if entry.is_none() || !scope.matches_plan(&packet.plan, packet.bif) {
        return NativeCounterLoopStep::Invalid as u32;
    }

    let entry = entry.expect("qualified selected ABI 3.1 counter-loop entry");
    let epoch = scope.code_epoch();
    let code_packet = CounterLoopCodePacket {
        plan: &packet.plan,
        bif: &packet.bif,
    };
    let mut runtime = CounterLoopRuntimePrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 1),
            AbiLayout::of::<CounterLoopRuntimePrefix<'_>>(),
        ),
        operation,
        interrupt: epoch,
    };
    let code = CounterLoopCodePrefix {
        header: AbiHeader::new(
            AbiKind::CODE_CTX,
            AbiVersion::new(3, 1),
            AbiLayout::of::<CounterLoopCodePrefix<'_>>(),
        ),
        packet: &code_packet,
    };
    let mut frame = CounterLoopFramePrefix {
        header: AbiHeader::new(
            AbiKind::NATIVE_FRAME,
            AbiVersion::new(3, 1),
            AbiLayout::of::<CounterLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>>(),
        ),
        lender: scope,
    };
    // SAFETY: The selected loader sealed this exact ABI 3.1 entry, local body,
    // and operation thunk. All three stack contexts borrow this invocation's
    // original lender and remain live until the generated entry returns.
    let status = unsafe {
        let entry: unsafe extern "C" fn(
            *mut CounterLoopRuntimePrefix<'_>,
            *const CounterLoopCodePrefix<'_>,
            *mut CounterLoopFramePrefix<'_, '_, '_, '_, '_, '_, '_>,
        ) -> u32 = core::mem::transmute(entry.as_ptr());
        entry(&mut runtime, &code, &mut frame)
    };
    #[cfg(test)]
    GENERATED_COUNTER_LOOP_ENTRIES.set(GENERATED_COUNTER_LOOP_ENTRIES.get().saturating_add(1));
    drop(frame);
    status
}
