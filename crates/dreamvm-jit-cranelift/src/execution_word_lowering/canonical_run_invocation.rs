//! Synchronous canonical-run helper bridge. No Dispatcher borrow survives a
//! helper return or generated child invocation.

use super::canonical_run_entry_adapter::{CanonicalCodePrefix, CanonicalRunPrefix};
use dreamvm_interp::{NativeCanonicalRunReceipt, NativeCanonicalRunScope};
use dreamvm_ir::Register;
use dreamvm_native_code::CanonicalRunOutcome as Outcome;
use std::sync::atomic::Ordering;

fn register(wire: u32) -> Option<Register> {
    let index = u16::try_from(wire & 0x7fff_ffff).ok()?;
    Some(if wire & 0x8000_0000 == 0 { Register::X(index) } else { Register::Y(index) })
}

/// The verified local thunk passes the same invocation prefix and exact code
/// view throughout one synchronous helper. The mutable scope loan ends before
/// returning to generated code; its own guard restores the Dispatcher even on
/// unwind. No term or register pointer is exposed to generated text.
fn with_leaf(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    ordinal: u32,
    operation: impl FnOnce(&mut NativeCanonicalRunScope<'_, '_, '_, '_>, &mut NativeCanonicalRunReceipt, &mut CanonicalRunPrefix) -> Outcome,
) -> u32 {
    if run.is_null() || code.is_null() { return Outcome::ProtocolError as u32; }
    // SAFETY: The producer and independent completed-object verification
    // establish that artifact-local calls receive the live invocation prefix.
    // No helper or child overlaps this unique borrow. The checks below verify
    // its contents; they do not establish the provenance of `run`.
    let run = unsafe { &mut *run };
    if run.scope.is_null() || run.active_code != code || run.source_ordinal != ordinal
        || run.code_epoch.is_null() || run.trace_generation.is_null() || run.debugger_attached.is_null()
    { return Outcome::ProtocolError as u32; }
    // SAFETY: The invocation owns these observer references and the scope for
    // the whole lexical call; generated code cannot alter their provenance.
    let (scope, epoch, trace, debugger) = unsafe {
        (&mut *(run.scope as *mut NativeCanonicalRunScope<'_, '_, '_, '_>),
         &*run.code_epoch, &*run.trace_generation, &*run.debugger_attached)
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _caught = dreamvm_resources::CaughtDispatch::new();
        let mut receipt = NativeCanonicalRunReceipt {
            source_ordinal: run.source_ordinal, source_ip: run.source_ip,
            paid_phase: run.paid_phase, reductions: run.reductions,
            instruction_steps: run.instruction_steps,
        };
        // Generated pure control may have advanced since the last helper.
        // Publish that verified unpaid position before observing an interrupt.
        if !scope.publish_before_source(receipt) { return Outcome::ProtocolError; }
        if epoch.load(Ordering::Acquire) != run.expected_epoch
            || trace.load(Ordering::Acquire) != run.expected_trace_generation
            || debugger.load(Ordering::Acquire)
        { return Outcome::Interrupt; }
        let status = operation(scope, &mut receipt, run);
        run.source_ordinal = receipt.source_ordinal;
        run.source_ip = receipt.source_ip;
        run.paid_phase = receipt.paid_phase;
        run.reductions = receipt.reductions;
        run.instruction_steps = receipt.instruction_steps;
        if let Some((reductions, steps, preemptible, pressure, cap)) = scope.slot_observations() {
            run.reductions = reductions;
            run.instruction_steps = steps;
            run.preemptible = u32::from(preemptible);
            run.allocation_pressure = u32::from(pressure);
            run.step_cap = cap;
        }
        status
    }));
    match outcome {
        Ok(status) => status as u32,
        Err(payload) => match scope.retain_framework_panic(payload) {
            Ok(()) => Outcome::Panicked as u32,
            Err(_payload) => std::process::abort(),
        },
    }
}

pub(super) extern "C" fn label(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32) -> u32 {
    with_leaf(run, code, source, |scope, receipt, _run| scope.label(receipt))
}

pub(super) extern "C" fn line(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32) -> u32 {
    with_leaf(run, code, source, |scope, receipt, _run| scope.line(receipt))
}

pub(super) extern "C" fn move_value(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, from: u32, to: u32) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.move_register(receipt, from, to))
}

pub(super) extern "C" fn swap(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, left: u32, right: u32) -> u32 {
    let (Some(left), Some(right)) = (register(left), register(right)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.swap_registers(receipt, left, right))
}

pub(super) extern "C" fn tuple_element(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, from: u32, index: u32, to: u32) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.tuple_element(receipt, from, index, to))
}

pub(super) extern "C" fn init_yregs(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, mask: u64) -> u32 {
    with_leaf(run, code, source, |scope, receipt, _run| scope.init_yregs(receipt, mask))
}


pub(super) extern "C" fn get_list(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, from: u32, head: u32, tail: u32) -> u32 {
    let (Some(from), Some(head), Some(tail)) = (register(from), register(head), register(tail)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.get_list(receipt, from, head, tail))
}

pub(super) extern "C" fn put_list(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, head: u32, tail: u32, destination: u32, kinds: u32) -> u32 {
    if kinds & !3 != 0 { return Outcome::ProtocolError as u32; }
    let decode = |value, bit| if kinds & bit == 0 { register(value).map(Some) } else { Some(None) };
    let (Some(head_reg), Some(tail_reg), Some(destination)) = (decode(head, 1), decode(tail, 2), register(destination)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| {
        if kinds == 0 {
            scope.put_list_registers(receipt, head_reg.expect("register kind"), tail_reg.expect("register kind"), destination)
        } else if (kinds & 1 != 0 && head != receipt.source_ip) || (kinds & 2 != 0 && tail != receipt.source_ip) {
            Outcome::ProtocolError
        } else {
            let coordinate = receipt.source_ip;
            scope.put_list_bound(receipt, head_reg, tail_reg, destination, coordinate)
        }
    })
}

pub(super) extern "C" fn put_tuple(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, destination: u32, coordinate: u32) -> u32 {
    let Some(destination) = register(destination) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.put_tuple(receipt, destination, coordinate))
}

pub(super) extern "C" fn scalar_prepare(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, left: u32, right: u32, kinds: u32) -> u32 {
    if kinds & !3 != 0 { return Outcome::ProtocolError as u32; }
    let decode = |value, bit| if kinds & bit == 0 { register(value).map(Some) } else { Some(None) };
    let (Some(left), Some(right)) = (decode(left, 1), decode(right, 2)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, run| scope.prepare_small_inputs(receipt, [left, right], &mut run.scalar_inputs))
}

pub(super) extern "C" fn scalar_publish(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, destination: u32, live: u32) -> u32 {
    let Some(destination) = register(destination) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, run| {
        scope.publish_small_result(receipt, destination, (live != u32::MAX).then_some(live), run.scalar_result)
    })
}

pub(super) extern "C" fn allocate(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, slots: u32, live: u32) -> u32 {
    let (Ok(slots), Ok(live)) = (u16::try_from(slots), u16::try_from(live)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.allocate_frame(receipt, slots, live))
}

pub(super) extern "C" fn allocate_heap(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, slots: u32, words: u32, live: u32) -> u32 {
    let (Ok(slots), Ok(live)) = (u16::try_from(slots), u16::try_from(live)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.allocate_heap_frame(receipt, slots, words, live))
}

pub(super) extern "C" fn test_heap(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, words: u32, live: u32) -> u32 {
    with_leaf(run, code, source, |scope, receipt, _run| scope.test_heap(receipt, words, live))
}

pub(super) extern "C" fn deallocate(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, slots: u32) -> u32 {
    let Ok(slots) = u16::try_from(slots) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.deallocate_frame(receipt, slots))
}

pub(super) extern "C" fn try_begin(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, y: u32, handler: u32) -> u32 {
    let Ok(y) = u16::try_from(y) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.try_begin(receipt, y, handler))
}

pub(super) extern "C" fn try_end(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, y: u32) -> u32 {
    let Ok(y) = u16::try_from(y) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt, _run| scope.try_end(receipt, y))
}
