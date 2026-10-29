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
    operation: impl FnOnce(&mut NativeCanonicalRunScope<'_, '_, '_, '_>, &mut NativeCanonicalRunReceipt) -> Outcome,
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
        let status = operation(scope, &mut receipt);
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
    with_leaf(run, code, source, |scope, receipt| scope.label(receipt))
}

pub(super) extern "C" fn line(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32) -> u32 {
    with_leaf(run, code, source, |scope, receipt| scope.line(receipt))
}

pub(super) extern "C" fn move_value(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, from: u32, to: u32) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt| scope.move_register(receipt, from, to))
}

pub(super) extern "C" fn swap(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, left: u32, right: u32) -> u32 {
    let (Some(left), Some(right)) = (register(left), register(right)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt| scope.swap_registers(receipt, left, right))
}

pub(super) extern "C" fn tuple_element(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, from: u32, index: u32, to: u32) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else { return Outcome::ProtocolError as u32 };
    with_leaf(run, code, source, |scope, receipt| scope.tuple_element(receipt, from, index, to))
}

pub(super) extern "C" fn init_yregs(run: *mut CanonicalRunPrefix, code: *const CanonicalCodePrefix, source: u32, mask: u64) -> u32 {
    with_leaf(run, code, source, |scope, receipt| scope.init_yregs(receipt, mask))
}
