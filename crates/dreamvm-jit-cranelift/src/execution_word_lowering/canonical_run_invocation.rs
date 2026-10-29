//! Synchronous canonical-run helper bridge. No Dispatcher borrow survives a
//! helper return or generated child invocation.
//!
//! Every raw helper is callable only from the inspected generated object with
//! the live invocation prefix and its exact retained code view. The producer
//! and completed-object verifier establish that provenance and unique access.

use super::canonical_run_entry_adapter::{CanonicalCodePrefix, CanonicalRunPrefix};
use dreamvm_interp::{NativeCanonicalRunReceipt, NativeCanonicalRunScope};
use dreamvm_ir::Register;
use dreamvm_native_code::CanonicalRunOutcome as Outcome;
use std::sync::atomic::Ordering;

#[derive(Clone, Copy)]
struct WaitingCaller {
    slot: usize,
    successor: u32,
    ip: usize,
    frame_depth: usize,
}

/// Invocation-local text custody and the unique canonical Dispatcher loan.
/// Waiting records carry only machine-control scalars; BEAM frames and terms
/// remain owned by the process.
pub(crate) struct CanonicalRunContext<'invoke, 'scope, 'dispatch, 'ctx, 'heap> {
    scope: NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap>,
    service: &'invoke crate::native_code_service::NativeCodeService,
    slots: &'invoke mut crate::native_code_service::CanonicalCodeSlots,
    active_slot: usize,
    waiting: [Option<WaitingCaller>; crate::native_code_service::CanonicalCodeSlots::CAPACITY],
    depth: usize,
    #[cfg(test)]
    observed_pair_depth: Option<usize>,
}

// The enclosing verified invocation owns these atomics throughout the call.
unsafe fn observers_current(run: &CanonicalRunPrefix) -> bool {
    // SAFETY: `with_leaf` checked the pointers and the lexical invocation
    // retains their original owners for the entire synchronous run.
    unsafe {
        (*run.code_epoch).load(Ordering::Acquire) == run.expected_epoch
            && (*run.trace_generation).load(Ordering::Acquire) == run.expected_trace_generation
            && !(*run.debugger_attached).load(Ordering::Acquire)
    }
}

fn register(wire: u32) -> Option<Register> {
    let index = u16::try_from(wire & 0x7fff_ffff).ok()?;
    Some(if wire & 0x8000_0000 == 0 {
        Register::X(index)
    } else {
        Register::Y(index)
    })
}

/// The verified local thunk passes the same invocation prefix and exact code
/// view throughout one synchronous helper. The mutable scope loan ends before
/// returning to generated code; its own guard restores the Dispatcher even on
/// unwind. No term or register pointer is exposed to generated text.
unsafe fn with_leaf(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    ordinal: u32,
    operation: impl FnOnce(
        &mut CanonicalRunContext<'_, '_, '_, '_, '_>,
        &mut NativeCanonicalRunReceipt,
        &mut CanonicalRunPrefix,
    ) -> Outcome,
) -> u32 {
    if run.is_null() || code.is_null() {
        return Outcome::ProtocolError as u32;
    }
    // SAFETY: The producer and independent completed-object verification
    // establish that artifact-local calls receive the live invocation prefix.
    // No helper or child overlaps this unique borrow. The checks below verify
    // its contents; they do not establish the provenance of `run`.
    let run = unsafe { &mut *run };
    if run.scope.is_null()
        || run.active_code != code
        || run.source_ordinal != ordinal
        || run.code_epoch.is_null()
        || run.trace_generation.is_null()
        || run.debugger_attached.is_null()
    {
        return Outcome::ProtocolError as u32;
    }
    // SAFETY: The invocation owns these observer references and the scope for
    // the whole lexical call; generated code cannot alter their provenance.
    let (scope, epoch, trace, debugger) = unsafe {
        (
            &mut *(run.scope as *mut CanonicalRunContext<'_, '_, '_, '_, '_>),
            &*run.code_epoch,
            &*run.trace_generation,
            &*run.debugger_attached,
        )
    };
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _caught = dreamvm_resources::CaughtDispatch::new();
        let mut receipt = NativeCanonicalRunReceipt {
            source_ordinal: run.source_ordinal,
            source_ip: run.source_ip,
            paid_phase: run.paid_phase,
            reductions: run.reductions,
            instruction_steps: run.instruction_steps,
        };
        // Generated pure control may have advanced since the last helper.
        // Publish that verified unpaid position before observing an interrupt.
        if !scope.scope.publish_before_source(receipt) {
            return Outcome::ProtocolError;
        }
        if epoch.load(Ordering::Acquire) != run.expected_epoch
            || trace.load(Ordering::Acquire) != run.expected_trace_generation
            || debugger.load(Ordering::Acquire)
        {
            return Outcome::Interrupt;
        }
        #[cfg(all(test, feature = "test-observability"))]
        if observation::force_at_child(scope) {
            return Outcome::BeforeSource;
        }
        #[cfg(test)]
        let (observed_plan, observed_depth) =
            (scope.slots.plan_fingerprint(scope.active_slot), scope.depth);
        #[cfg(test)]
        let (semantic, before_steps) = (
            scope.slots.is_semantic_source(scope.active_slot, ordinal),
            receipt.instruction_steps,
        );
        let status = operation(scope, &mut receipt, run);
        run.source_ordinal = receipt.source_ordinal;
        run.source_ip = receipt.source_ip;
        run.paid_phase = receipt.paid_phase;
        run.reductions = receipt.reductions;
        run.instruction_steps = receipt.instruction_steps;
        if let Some((reductions, steps, preemptible, pressure, cap)) =
            scope.scope.slot_observations()
        {
            run.reductions = reductions;
            run.instruction_steps = steps;
            run.preemptible = u32::from(preemptible);
            run.allocation_pressure = u32::from(pressure);
            run.step_cap = cap;
        }
        #[cfg(all(test, feature = "test-observability"))]
        let reason = dreamvm_interp::test_canonical_run_leaf_refusal();
        #[cfg(all(test, not(feature = "test-observability")))]
        let reason = 0;
        #[cfg(test)]
        observation::completed(
            observed_plan,
            observed_depth,
            receipt.source_ip,
            run.allocation_pressure != 0,
            reason,
            status,
            semantic && receipt.instruction_steps > before_steps,
        );
        status
    }));
    match outcome {
        Ok(status) => status as u32,
        Err(payload) => match scope.scope.retain_framework_panic(payload) {
            Ok(()) => Outcome::Panicked as u32,
            Err(_payload) => std::process::abort(),
        },
    }
}

pub(super) unsafe extern "C" fn label(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.label(receipt)
        })
    }
}

pub(super) unsafe extern "C" fn line(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.line(receipt)
        })
    }
}

pub(super) unsafe extern "C" fn move_value(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    from: u32,
    to: u32,
) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.move_register(receipt, from, to)
        })
    }
}

pub(super) unsafe extern "C" fn swap(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    left: u32,
    right: u32,
) -> u32 {
    let (Some(left), Some(right)) = (register(left), register(right)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.swap_registers(receipt, left, right)
        })
    }
}

pub(super) unsafe extern "C" fn tuple_element(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    from: u32,
    index: u32,
    to: u32,
) -> u32 {
    let (Some(from), Some(to)) = (register(from), register(to)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.tuple_element(receipt, from, index, to)
        })
    }
}

pub(super) unsafe extern "C" fn init_yregs(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    mask: u64,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.init_yregs(receipt, mask)
        })
    }
}

pub(super) unsafe extern "C" fn get_list(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    from: u32,
    head: u32,
    tail: u32,
) -> u32 {
    let (Some(from), Some(head), Some(tail)) = (register(from), register(head), register(tail))
    else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.get_list(receipt, from, head, tail)
        })
    }
}

pub(super) unsafe extern "C" fn put_list(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    head: u32,
    tail: u32,
    destination: u32,
    kinds: u32,
) -> u32 {
    if kinds & !3 != 0 {
        return Outcome::ProtocolError as u32;
    }
    let decode = |value, bit| {
        if kinds & bit == 0 {
            register(value).map(Some)
        } else {
            Some(None)
        }
    };
    let (Some(head_reg), Some(tail_reg), Some(destination)) =
        (decode(head, 1), decode(tail, 2), register(destination))
    else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            if kinds == 0 {
                scope.scope.put_list_registers(
                    receipt,
                    head_reg.expect("register kind"),
                    tail_reg.expect("register kind"),
                    destination,
                )
            } else if (kinds & 1 != 0 && head != receipt.source_ip)
                || (kinds & 2 != 0 && tail != receipt.source_ip)
            {
                Outcome::ProtocolError
            } else {
                let coordinate = receipt.source_ip;
                scope
                    .scope
                    .put_list_bound(receipt, head_reg, tail_reg, destination, coordinate)
            }
        })
    }
}

pub(super) unsafe extern "C" fn put_tuple(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    destination: u32,
    coordinate: u32,
) -> u32 {
    let Some(destination) = register(destination) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.put_tuple(receipt, destination, coordinate)
        })
    }
}

pub(super) unsafe extern "C" fn scalar_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    left: u32,
    right: u32,
    kinds: u32,
) -> u32 {
    if kinds & !3 != 0 {
        return Outcome::ProtocolError as u32;
    }
    let decode = |value, bit| {
        if kinds & bit == 0 {
            register(value).map(Some)
        } else {
            Some(None)
        }
    };
    let (Some(left), Some(right)) = (decode(left, 1), decode(right, 2)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, run| {
            scope
                .scope
                .prepare_small_inputs(receipt, [left, right], &mut run.scalar_inputs)
        })
    }
}

pub(super) unsafe extern "C" fn scalar_publish(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    destination: u32,
    live: u32,
) -> u32 {
    let Some(destination) = register(destination) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            #[cfg(test)]
            let plan = context.slots.plan_fingerprint(context.active_slot);
            let status = context.scope.publish_small_result(
                receipt,
                destination,
                (live != u32::MAX).then_some(live),
                run.scalar_result,
            );
            #[cfg(test)]
            observation::scalar_published(plan, status);
            status
        })
    }
}

pub(super) unsafe extern "C" fn allocate(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    slots: u32,
    live: u32,
) -> u32 {
    let (Ok(slots), Ok(live)) = (u16::try_from(slots), u16::try_from(live)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.allocate_frame(receipt, slots, live)
        })
    }
}

pub(super) unsafe extern "C" fn allocate_heap(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    slots: u32,
    words: u32,
    live: u32,
) -> u32 {
    let (Ok(slots), Ok(live)) = (u16::try_from(slots), u16::try_from(live)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.allocate_heap_frame(receipt, slots, words, live)
        })
    }
}

pub(super) unsafe extern "C" fn test_heap(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    words: u32,
    live: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.test_heap(receipt, words, live)
        })
    }
}

pub(super) unsafe extern "C" fn deallocate(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    slots: u32,
) -> u32 {
    let Ok(slots) = u16::try_from(slots) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.deallocate_frame(receipt, slots)
        })
    }
}

pub(super) unsafe extern "C" fn try_begin(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    y: u32,
    handler: u32,
) -> u32 {
    let Ok(y) = u16::try_from(y) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.try_begin(receipt, y, handler)
        })
    }
}

pub(super) unsafe extern "C" fn try_end(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    y: u32,
) -> u32 {
    let Ok(y) = u16::try_from(y) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |scope, receipt, _run| {
            scope.scope.try_end(receipt, y)
        })
    }
}

// The run carries the live observer pointers checked by `with_leaf`.
unsafe fn prepare_local_call(
    context: &mut CanonicalRunContext<'_, '_, '_, '_, '_>,
    receipt: &mut NativeCanonicalRunReceipt,
    run: &mut CanonicalRunPrefix,
    label: u32,
    arity: u32,
    tail: bool,
) -> Outcome {
    if !tail && context.depth == context.waiting.len() {
        return Outcome::BeforeSource;
    }
    let continuation = if tail {
        None
    } else {
        let Some(value) = context
            .slots
            .continuation(context.active_slot, receipt.source_ordinal)
        else {
            return Outcome::BeforeSource;
        };
        Some(value)
    };
    let active_slot = context.active_slot;
    let service = context.service;
    let slots = &mut *context.slots;
    let target = context
        .scope
        .with_local_call_target(
            *receipt,
            label,
            arity,
            |callable, server, _bifs, ip, arity, frame_depth| {
                let frame_depth = if tail {
                    frame_depth
                } else {
                    frame_depth.checked_add(1)?
                };
                let target_ip = u32::try_from(ip).ok()?;
                if let Some((index, target)) = slots.find_entry(callable, ip) {
                    return Some((target, index, target_ip, frame_depth));
                }
                if !slots.has_capacity() {
                    return None;
                }
                let binding = service.bind_ready_canonical_run(server, callable, ip, arity)?;
                let index = slots.used();
                match slots.insert(binding, callable, ip) {
                    Ok(target) => Some((target, index, target_ip, frame_depth)),
                    Err(binding) => {
                        // Capacity was checked with the same unique slot borrow.
                        // An impossible failure must not drop a lease under the lender.
                        if let Err(_binding) = slots.retain_refused(binding) {
                            std::process::abort();
                        }
                        None
                    }
                }
            },
        )
        .flatten();
    let Some((target, slot, target_ip, frame_depth)) = target else {
        return Outcome::BeforeSource;
    };
    if !unsafe { observers_current(run) } {
        return Outcome::Interrupt;
    }
    let status = context
        .scope
        .commit_local_call(receipt, label, arity, target_ip as usize, tail);
    if status != Outcome::CallReady {
        return status;
    }
    run.target = target;
    if tail {
        // The committed target inherits the existing waiting caller. Its
        // machine frame starts only after this one returns to the trampoline.
        context.active_slot = slot;
        run.active_code = target.code;
        receipt.source_ordinal = target.ordinal;
        receipt.source_ip = target_ip;
        receipt.paid_phase = 0;
        return Outcome::TailReady;
    } else {
        let (successor, ip) = continuation.expect("non-tail call retained its continuation");
        context.waiting[context.depth] = Some(WaitingCaller {
            slot: active_slot,
            successor,
            ip,
            frame_depth,
        });
        context.depth += 1;
        context.active_slot = slot;
        run.active_code = target.code;
    }
    Outcome::CallReady
}

pub(super) unsafe extern "C" fn local_call_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    label: u32,
    arity: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            prepare_local_call(context, receipt, run, label, arity, false)
        })
    }
}

pub(super) unsafe extern "C" fn local_tail_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    label: u32,
    arity: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            prepare_local_call(context, receipt, run, label, arity, true)
        })
    }
}

pub(super) unsafe extern "C" fn return_restore(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let Some(index) = context.depth.checked_sub(1) else {
                return Outcome::BeforeSource;
            };
            let Some(waiting) = context.waiting[index] else {
                return Outcome::ProtocolError;
            };
            let Some(binding) = context.slots.binding(waiting.slot) else {
                return Outcome::ProtocolError;
            };
            let status = context.scope.restore_call_return(
                receipt,
                waiting.ip,
                waiting.frame_depth,
                |callable| binding.matches_activation(callable),
            );
            if status != Outcome::ReturnRestored {
                return status;
            }
            let Some(parent) = context.slots.target(waiting.slot, waiting.successor) else {
                return Outcome::Handoff;
            };
            context.waiting[index] = None;
            context.depth = index;
            context.active_slot = waiting.slot;
            run.active_code = parent.code;
            receipt.source_ordinal = waiting.successor;
            let Ok(ip) = u32::try_from(waiting.ip) else {
                return Outcome::Handoff;
            };
            receipt.source_ip = ip;
            #[cfg(test)]
            if context.observed_pair_depth == Some(index + 1) {
                observation::pair_completed();
                context.observed_pair_depth = None;
            }
            Outcome::ReturnRestored
        })
    }
}

pub(super) unsafe extern "C" fn loop_rec(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    destination: u32,
    fail: u32,
) -> u32 {
    let Some(destination) = register(destination) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut found = false;
            let status = context
                .scope
                .loop_rec(receipt, destination, fail, &mut found);
            if status == Outcome::Continue {
                run.predicate = u32::from(found);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn loop_rec_end(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    label: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.loop_rec_end(receipt, label)
        })
    }
}

pub(super) unsafe extern "C" fn remove_message(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.remove_message(receipt)
        })
    }
}

pub(super) unsafe extern "C" fn wait(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    label: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.wait(receipt, label)
        })
    }
}

pub(super) unsafe extern "C" fn self_bif(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    coordinate: u32,
    destination: u32,
) -> u32 {
    let Some(destination) = register(destination) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.self_bif(receipt, coordinate, destination)
        })
    }
}

pub(super) unsafe extern "C" fn send(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.send(receipt)
        })
    }
}

pub(super) unsafe extern "C" fn is_eq_exact(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    left: u32,
    right: u32,
    kinds: u32,
    fail: u32,
) -> u32 {
    if kinds & !3 != 0 {
        return Outcome::ProtocolError as u32;
    }
    let decode = |value, bit| {
        if kinds & bit == 0 {
            register(value).map(Some)
        } else {
            Some(None)
        }
    };
    let (Some(left_reg), Some(right_reg)) = (decode(left, 1), decode(right, 2)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            if (kinds & 1 != 0 && left != receipt.source_ip)
                || (kinds & 2 != 0 && right != receipt.source_ip)
            {
                return Outcome::ProtocolError;
            }
            let mut passed = false;
            let status = context
                .scope
                .is_eq_exact(receipt, left_reg, right_reg, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn tagged_tuple(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    arity: u32,
    coordinate: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status =
                context
                    .scope
                    .tagged_tuple(receipt, operand, arity, coordinate, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn select_val(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    coordinate: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            context
                .scope
                .select_val(receipt, operand, coordinate, &mut run.predicate)
        })
    }
}

pub(super) unsafe extern "C" fn select_tuple_arity(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    coordinate: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            context
                .scope
                .select_tuple_arity(receipt, operand, coordinate, &mut run.predicate)
        })
    }
}

pub(super) unsafe extern "C" fn external_call_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    coordinate: u32,
    arity: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            if context.depth == context.waiting.len() {
                return Outcome::BeforeSource;
            }
            let Some((successor, ip)) = context
                .slots
                .continuation(context.active_slot, receipt.source_ordinal)
            else {
                return Outcome::BeforeSource;
            };
            let active_slot = context.active_slot;
            let service = context.service;
            #[cfg(test)]
            let observed_parent = context.slots.plan_fingerprint(context.active_slot);
            let slots = &mut *context.slots;
            let (status, target) = context.scope.commit_external_call(
                receipt,
                coordinate,
                arity,
                false,
                || observers_current(run),
                |callable, server, target_ip, arity, frame_depth| {
                    let frame_depth = frame_depth.checked_add(1)?;
                    if let Some((index, target)) = slots.find_entry(callable, target_ip) {
                        return Some((target, index, frame_depth));
                    }
                    if !slots.has_capacity() {
                        return None;
                    }
                    let binding =
                        service.bind_ready_canonical_run(server, callable, target_ip, arity)?;
                    let index = slots.used();
                    match slots.insert(binding, callable, target_ip) {
                        Ok(target) => Some((target, index, frame_depth)),
                        Err(binding) => {
                            if let Err(_binding) = slots.retain_refused(binding) {
                                std::process::abort();
                            }
                            None
                        }
                    }
                },
            );
            #[cfg(test)]
            observation::external(observed_parent, status);
            if status != Outcome::CallReady {
                return status;
            }
            let Some((target, slot, frame_depth)) = target else {
                return Outcome::ProtocolError;
            };
            context.waiting[context.depth] = Some(WaitingCaller {
                slot: active_slot,
                successor,
                ip,
                frame_depth,
            });
            context.depth += 1;
            #[cfg(test)]
            if observation::is_fixture_pair(
                context.slots.plan_fingerprint(active_slot),
                context.slots.plan_fingerprint(slot),
            ) {
                context.observed_pair_depth = Some(context.depth);
            }
            context.active_slot = slot;
            run.target = target;
            run.active_code = target.code;
            Outcome::CallReady
        })
    }
}

pub(super) unsafe extern "C" fn external_tail_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    coordinate: u32,
    arity: u32,
) -> u32 {
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let service = context.service;
            let slots = &mut *context.slots;
            let (status, target) = context.scope.commit_external_call(
                receipt,
                coordinate,
                arity,
                true,
                || observers_current(run),
                |callable, server, target_ip, target_arity, _frame_depth| {
                    let target_ip_wire = u32::try_from(target_ip).ok()?;
                    if let Some((index, target)) = slots.find_entry(callable, target_ip) {
                        return Some((target, index, target_ip_wire));
                    }
                    if !slots.has_capacity() {
                        return None;
                    }
                    let binding = service.bind_ready_canonical_run(
                        server,
                        callable,
                        target_ip,
                        target_arity,
                    )?;
                    let index = slots.used();
                    match slots.insert(binding, callable, target_ip) {
                        Ok(target) => Some((target, index, target_ip_wire)),
                        Err(binding) => {
                            if let Err(_binding) = slots.retain_refused(binding) {
                                std::process::abort();
                            }
                            None
                        }
                    }
                },
            );
            if status != Outcome::TailReady {
                return status;
            }
            let Some((target, slot, target_ip)) = target else {
                return Outcome::ProtocolError;
            };
            context.active_slot = slot;
            run.target = target;
            run.active_code = target.code;
            receipt.source_ordinal = target.ordinal;
            receipt.source_ip = target_ip;
            receipt.paid_phase = 0;
            Outcome::TailReady
        })
    }
}

pub(super) unsafe extern "C" fn fun_call_prepare(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    fun: u32,
    arity: u32,
) -> u32 {
    let Some(fun) = register(fun) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            if context.depth == context.waiting.len() {
                return Outcome::BeforeSource;
            }
            let Some((successor, ip)) = context
                .slots
                .continuation(context.active_slot, receipt.source_ordinal)
            else {
                return Outcome::BeforeSource;
            };
            let active_slot = context.active_slot;
            let service = context.service;
            let slots = &mut *context.slots;
            let (status, target) = context.scope.commit_fun(
                receipt,
                fun,
                arity,
                || observers_current(run),
                |callable, server, target_ip, target_arity, frame_depth| {
                    let frame_depth = frame_depth.checked_add(1)?;
                    if let Some((index, target)) = slots.find_entry(callable, target_ip) {
                        return Some((target, index, frame_depth));
                    }
                    if !slots.has_capacity() {
                        return None;
                    }
                    let binding = service.bind_ready_canonical_run(
                        server,
                        callable,
                        target_ip,
                        target_arity,
                    )?;
                    let index = slots.used();
                    match slots.insert(binding, callable, target_ip) {
                        Ok(target) => Some((target, index, frame_depth)),
                        Err(binding) => {
                            if let Err(_binding) = slots.retain_refused(binding) {
                                std::process::abort();
                            }
                            None
                        }
                    }
                },
            );
            if status != Outcome::CallReady {
                return status;
            }
            let Some((target, slot, frame_depth)) = target else {
                return Outcome::ProtocolError;
            };
            context.waiting[context.depth] = Some(WaitingCaller {
                slot: active_slot,
                successor,
                ip,
                frame_depth,
            });
            context.depth += 1;
            context.active_slot = slot;
            run.target = target;
            run.active_code = target.code;
            Outcome::CallReady
        })
    }
}

pub(crate) struct CanonicalRunInvocationResult {
    pub(crate) status: u32,
    pub(crate) output: Option<dreamvm_interp::NativeCanonicalRunOutput>,
    pub(crate) panic: Option<Box<dyn core::any::Any + Send>>,
}

/// Invoke one closed object while the caller retains its finalized code slots.
pub(crate) fn invoke_canonical_run<'invoke, 'scope, 'dispatch, 'ctx, 'heap>(
    service: &'invoke crate::native_code_service::NativeCodeService,
    slots: &'invoke mut crate::native_code_service::CanonicalCodeSlots,
    scope: NativeCanonicalRunScope<'scope, 'dispatch, 'ctx, 'heap>,
    initial: super::canonical_run_entry_adapter::CanonicalTargetView,
    source_ip: u32,
    expected_epoch: u64,
) -> Option<CanonicalRunInvocationResult> {
    use super::canonical_run_entry_adapter::CanonicalRunHelpers;
    use dreamvm_native_code::{AbiHeader, AbiKind, AbiLayout, AbiVersion};
    let mut context = CanonicalRunContext {
        scope,
        service,
        slots,
        active_slot: 0,
        waiting: [None; crate::native_code_service::CanonicalCodeSlots::CAPACITY],
        depth: 0,
        #[cfg(test)]
        observed_pair_depth: None,
    };
    let valid_initial = context.scope.current_source_is(source_ip)
        && context
            .slots
            .target(0, initial.ordinal)
            .is_some_and(|qualified| {
                qualified.entry == initial.entry && qualified.code == initial.code
            })
        && context.slots.matches_source(0, initial.ordinal, source_ip)
        && context.slots.binding(0).is_some_and(|binding| {
            context
                .scope
                .matches_current_callable(|callable| binding.matches_activation(callable))
        });
    if !valid_initial {
        return None;
    }
    let (trace, expected_trace, debugger) = context.scope.trace_observations()?;
    let (reductions, steps, preemptible, pressure, cap) = context.scope.slot_observations()?;
    if trace.is_null() || debugger.is_null() || initial.entry.is_null() || initial.code.is_null() {
        return None;
    }
    let epoch: *const std::sync::atomic::AtomicU64 = context.scope.code_epoch();
    // SAFETY: These pointers were borrowed from the live Dispatcher and its
    // VM registry, both retained for the entire lexical invocation.
    let observers_ready = unsafe {
        (*epoch).load(Ordering::Acquire) == expected_epoch
            && (*trace).load(Ordering::Acquire) == expected_trace
            && !(*debugger).load(Ordering::Acquire)
    };
    if !observers_ready {
        return None;
    }
    let expected_code = AbiHeader::new(
        AbiKind::CODE_CTX,
        AbiVersion::new(3, 6),
        AbiLayout::of::<CanonicalCodePrefix>(),
    );
    // SAFETY: The slot box is finalized before entry and owns this exact code
    // prefix and its bound text for the complete lexical invocation.
    if unsafe { (*initial.code).header } != expected_code {
        return None;
    }
    let mut run = CanonicalRunPrefix {
        header: AbiHeader::new(
            AbiKind::RUNTIME_CTX,
            AbiVersion::new(3, 6),
            AbiLayout::of::<CanonicalRunPrefix>(),
        ),
        scope: (&mut context as *mut CanonicalRunContext<'_, '_, '_, '_, '_>).cast(),
        active_code: initial.code,
        helpers: CanonicalRunHelpers {
            label,
            line,
            tagged_tuple,
            is_eq_exact,
            is_ge,
            is_lt,
            is_integer,
            is_tuple,
            is_nonempty_list,
            is_reference,
            test_arity,
            is_nil,
            move_literal,
            loop_rec,
            loop_rec_end,
            remove_message,
            wait,
            send,
            self_bif,
            allocate,
            allocate_heap,
            deallocate,
            init_yregs,
            move_value,
            swap,
            get_tuple_element: tuple_element,
            get_list,
            put_list,
            select_val,
            select_tuple_arity,
            try_begin,
            try_end,
            test_heap,
            put_tuple,
            scalar_prepare,
            scalar_publish,
            local_call_prepare,
            local_tail_prepare,
            external_call_prepare,
            external_tail_prepare,
            fun_call_prepare,
            return_restore,
        },
        code_epoch: epoch,
        trace_generation: trace,
        debugger_attached: debugger,
        expected_epoch,
        expected_trace_generation: expected_trace,
        scalar_inputs: [0; 2],
        scalar_result: 0,
        predicate: 0,
        source_ordinal: initial.ordinal,
        source_ip,
        paid_phase: 0,
        reductions,
        instruction_steps: steps,
        preemptible: u32::from(preemptible),
        allocation_pressure: u32::from(pressure),
        step_cap: cap,
        target: initial,
    };
    // SAFETY: The qualified entry and its code prefix come from one retained
    // generation-bound inspected object. Its completed verifier establishes the
    // entry signature and every helper/control transfer for this live prefix.
    #[cfg(test)]
    observation::entered(context.slots.plan_fingerprint(context.active_slot));
    let mut current = initial;
    let mut status = loop {
        // SAFETY: Each paired target is retained by the same bounded code
        // slots until all generated frames and the Dispatcher lender end.
        let status = unsafe {
            let entry: unsafe extern "C" fn(
                *mut CanonicalRunPrefix,
                *const CanonicalCodePrefix,
                u32,
            ) -> u32 = core::mem::transmute(current.entry);
            entry(&mut run, current.code, current.ordinal)
        };
        if status != Outcome::TailReady as u32 {
            break status;
        }
        let target = run.target;
        let valid = context
            .slots
            .target(context.active_slot, target.ordinal)
            .is_some_and(|qualified| {
                qualified.code == target.code && qualified.entry == target.entry
            })
            && run.active_code == target.code;
        if !valid {
            break Outcome::ProtocolError as u32;
        }
        current = target;
    };
    #[cfg(test)]
    {
        observation::escaped(
            context.slots.plan_fingerprint(context.active_slot),
            run.source_ip,
            status,
        );
        if context.observed_pair_depth.is_some() {
            observation::pair_escaped();
        }
    }
    if matches!(
        Outcome::from_wire(status),
        Some(Outcome::BeforeSource | Outcome::Interrupt | Outcome::Yield)
    ) {
        let receipt = NativeCanonicalRunReceipt {
            source_ordinal: run.source_ordinal,
            source_ip: run.source_ip,
            paid_phase: run.paid_phase,
            reductions: run.reductions,
            instruction_steps: run.instruction_steps,
        };
        let valid = context.slots.matches_source(
            context.active_slot,
            receipt.source_ordinal,
            receipt.source_ip,
        ) && context
            .slots
            .target(context.active_slot, receipt.source_ordinal)
            .is_some_and(|target| target.code == run.active_code)
            && context
                .slots
                .binding(context.active_slot)
                .is_some_and(|binding| {
                    context
                        .scope
                        .matches_current_callable(|callable| binding.matches_activation(callable))
                })
            && context.scope.publish_before_source(receipt);
        if !valid {
            status = Outcome::ProtocolError as u32;
        }
    }
    let (output, panic) = context.scope.into_output();
    Some(CanonicalRunInvocationResult {
        status,
        output,
        panic,
    })
}

pub(super) unsafe extern "C" fn is_integer(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context
                .scope
                .is_integer(receipt, operand, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_nil(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context.scope.is_nil(receipt, operand, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_tuple(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context.scope.is_tuple(receipt, operand, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_nonempty_list(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context
                .scope
                .is_nonempty_list(receipt, operand, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_reference(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context
                .scope
                .is_reference(receipt, operand, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn test_arity(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    operand: u32,
    arity: u32,
    fail: u32,
) -> u32 {
    let Some(operand) = register(operand) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            let mut passed = false;
            let status = context
                .scope
                .test_arity(receipt, operand, arity, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_ge(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    left: u32,
    right: u32,
    kinds: u32,
    fail: u32,
) -> u32 {
    if kinds & !3 != 0 {
        return Outcome::ProtocolError as u32;
    }
    let decode = |value, bit| {
        if kinds & bit == 0 {
            register(value).map(Some)
        } else {
            Some(None)
        }
    };
    let (Some(left_reg), Some(right_reg)) = (decode(left, 1), decode(right, 2)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            if (kinds & 1 != 0 && left != receipt.source_ip)
                || (kinds & 2 != 0 && right != receipt.source_ip)
            {
                return Outcome::ProtocolError;
            }
            let mut passed = false;
            let status = context
                .scope
                .is_ge(receipt, left_reg, right_reg, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn is_lt(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    left: u32,
    right: u32,
    kinds: u32,
    fail: u32,
) -> u32 {
    if kinds & !3 != 0 {
        return Outcome::ProtocolError as u32;
    }
    let decode = |value, bit| {
        if kinds & bit == 0 {
            register(value).map(Some)
        } else {
            Some(None)
        }
    };
    let (Some(left_reg), Some(right_reg)) = (decode(left, 1), decode(right, 2)) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, run| {
            if (kinds & 1 != 0 && left != receipt.source_ip)
                || (kinds & 2 != 0 && right != receipt.source_ip)
            {
                return Outcome::ProtocolError;
            }
            let mut passed = false;
            let status = context
                .scope
                .is_lt(receipt, left_reg, right_reg, fail, &mut passed);
            if status == Outcome::Continue {
                run.predicate = u32::from(passed);
            }
            status
        })
    }
}

pub(super) unsafe extern "C" fn move_literal(
    run: *mut CanonicalRunPrefix,
    code: *const CanonicalCodePrefix,
    source: u32,
    coordinate: u32,
    destination: u32,
) -> u32 {
    let Some(destination) = register(destination) else {
        return Outcome::ProtocolError as u32;
    };
    unsafe {
        with_leaf(run, code, source, |context, receipt, _run| {
            context.scope.move_literal(receipt, coordinate, destination)
        })
    }
}

#[cfg(test)]
pub(crate) mod observation {
    use std::cell::Cell;

    #[derive(Clone, Copy)]
    struct GenPlans {
        client: [u8; 32],
        reply: [u8; 32],
        servers: [[u8; 32]; 2],
        callback: [u8; 32],
    }

    #[derive(Clone, Copy, Default, Debug)]
    pub(crate) struct Counts {
        pub(crate) gen_client_steps: u32,
        pub(crate) gen_server_steps: u32,
        pub(crate) gen_callback_steps: u32,
        pub(crate) gen_callback_scalar_publications: u32,
        pub(crate) gen_reply_steps: u32,
        pub(crate) ring_steps: u32,
        pub(crate) ring_scalar_publications: u32,
        pub(crate) parent_entries: u32,
        pub(crate) parent_steps: u32,
        pub(crate) parent_before_source: Option<u32>,
        pub(crate) parent_last_before_source: Option<u32>,
        pub(crate) parent_helper_before: Option<u32>,
        pub(crate) parent_pressure_on_refusal: bool,
        pub(crate) parent_refusal_reason: u8,
        pub(crate) parent_exit_status: Option<u32>,
        pub(crate) external_ready: u32,
        pub(crate) external_declined: u32,
        pub(crate) pair_completed: u32,
        pub(crate) pair_escapes: u32,
        pub(crate) linked_child_steps: u32,
        pub(crate) restored_calls: u32,
        pub(crate) tail_transfers: u32,
        pub(crate) forced_minor: bool,
        pub(crate) forced_heap: Option<(u16, u16, usize, usize, usize, usize, usize)>,
        pub(crate) root_inventory: Option<(usize, usize, usize, bool, bool)>,
    }
    thread_local! {
        static GEN_PLANS: Cell<Option<GenPlans>> = const { Cell::new(None) };
        static RING_PLAN: Cell<Option<[u8; 32]>> = const { Cell::new(None) };
        static PARENT_PLAN: Cell<Option<[u8; 32]>> = const { Cell::new(None) };
        static CHILD_PLAN: Cell<Option<[u8; 32]>> = const { Cell::new(None) };
        static LOOP_PLAN: Cell<Option<[u8; 32]>> = const { Cell::new(None) };
        static CHILD_PID: std::cell::RefCell<Option<dreamvm_term::Pid>> = const { std::cell::RefCell::new(None) };
        static FORCE_MINOR: Cell<bool> = const { Cell::new(false) };
        static COUNTS: Cell<Counts> = const { Cell::new(Counts { gen_client_steps: 0, gen_server_steps: 0, gen_callback_steps: 0, gen_callback_scalar_publications: 0, gen_reply_steps: 0, ring_steps: 0, ring_scalar_publications: 0, parent_entries: 0, parent_steps: 0, parent_before_source: None, parent_last_before_source: None, parent_helper_before: None, parent_pressure_on_refusal: false, parent_refusal_reason: 0, parent_exit_status: None, external_ready: 0, external_declined: 0, pair_completed: 0, pair_escapes: 0, linked_child_steps: 0, restored_calls: 0, tail_transfers: 0, forced_minor: false, forced_heap: None, root_inventory: None }) };
    }
    pub(crate) fn begin_gen_server(
        client: [u8; 32],
        reply: [u8; 32],
        server: [[u8; 32]; 2],
        callback: [u8; 32],
    ) {
        RING_PLAN.set(None);
        PARENT_PLAN.set(None);
        CHILD_PLAN.set(None);
        LOOP_PLAN.set(None);
        COUNTS.set(Counts::default());
        FORCE_MINOR.set(false);
        GEN_PLANS.set(Some(GenPlans {
            client,
            reply,
            servers: server,
            callback,
        }));
    }
    pub(crate) fn begin(parent_plan: [u8; 32], child_plan: [u8; 32], loop_plan: [u8; 32]) {
        GEN_PLANS.set(None);
        RING_PLAN.set(None);
        PARENT_PLAN.set(Some(parent_plan));
        CHILD_PID.with_borrow_mut(|pid| *pid = None);
        CHILD_PLAN.set(Some(child_plan));
        LOOP_PLAN.set(Some(loop_plan));
        COUNTS.set(Counts::default());
        FORCE_MINOR.set(false);
    }
    pub(crate) fn begin_ring(plan: [u8; 32]) {
        GEN_PLANS.set(None);
        RING_PLAN.set(Some(plan));
        PARENT_PLAN.set(None);
        CHILD_PLAN.set(None);
        LOOP_PLAN.set(None);
        COUNTS.set(Counts::default());
        FORCE_MINOR.set(false);
    }
    pub(super) fn scalar_published(plan: Option<[u8; 32]>, status: super::Outcome) {
        if status == super::Outcome::Continue {
            let mut counts = COUNTS.get();
            if plan.is_some() && plan == RING_PLAN.get() {
                counts.ring_scalar_publications = counts.ring_scalar_publications.saturating_add(1);
            }
            if let (Some(plan), Some(plans)) = (plan, GEN_PLANS.get())
                && plan == plans.callback
            {
                counts.gen_callback_scalar_publications =
                    counts.gen_callback_scalar_publications.saturating_add(1);
            }
            COUNTS.set(counts);
        }
    }
    pub(crate) fn force_minor_once() {
        FORCE_MINOR.set(true);
    }
    pub(crate) fn child_pid() -> Option<dreamvm_term::Pid> {
        CHILD_PID.with_borrow(|pid| pid.clone())
    }
    pub(crate) fn snapshot() -> Counts {
        COUNTS.get()
    }
    pub(super) fn entered(plan: Option<[u8; 32]>) {
        if plan == PARENT_PLAN.get() {
            let mut counts = COUNTS.get();
            counts.parent_entries = counts.parent_entries.saturating_add(1);
            COUNTS.set(counts);
        }
    }
    pub(super) fn escaped(plan: Option<[u8; 32]>, ip: u32, status: u32) {
        if plan == PARENT_PLAN.get() {
            let mut counts = COUNTS.get();
            counts.parent_exit_status.get_or_insert(status);
            if status == super::Outcome::BeforeSource as u32 {
                counts.parent_before_source.get_or_insert(ip);
                counts.parent_last_before_source = Some(ip);
            }
            COUNTS.set(counts);
        }
    }
    pub(super) fn is_fixture_pair(parent: Option<[u8; 32]>, child: Option<[u8; 32]>) -> bool {
        parent.is_some()
            && parent == PARENT_PLAN.get()
            && child.is_some()
            && child == CHILD_PLAN.get()
    }
    pub(super) fn pair_completed() {
        let mut counts = COUNTS.get();
        counts.pair_completed = counts.pair_completed.saturating_add(1);
        COUNTS.set(counts);
    }
    pub(super) fn pair_escaped() {
        let mut counts = COUNTS.get();
        counts.pair_escapes = counts.pair_escapes.saturating_add(1);
        COUNTS.set(counts);
    }
    pub(super) fn external(plan: Option<[u8; 32]>, status: super::Outcome) {
        if plan == PARENT_PLAN.get() {
            let mut counts = COUNTS.get();
            if status == super::Outcome::CallReady {
                counts.external_ready = counts.external_ready.saturating_add(1);
            }
            if status == super::Outcome::BeforeSource {
                counts.external_declined = counts.external_declined.saturating_add(1);
            }
            COUNTS.set(counts);
        }
    }
    #[cfg(feature = "test-observability")]
    pub(super) fn force_at_child(
        context: &mut super::CanonicalRunContext<'_, '_, '_, '_, '_>,
    ) -> bool {
        if !FORCE_MINOR.get()
            || context.depth == 0
            || COUNTS.get().linked_child_steps == 0
            || context.slots.plan_fingerprint(context.active_slot) != CHILD_PLAN.get()
        {
            return false;
        }
        FORCE_MINOR.set(false);
        let inventory = context.scope.test_parent_y_root_inventory();
        let (pid, x, y, other, retained_workspace, young) = match inventory {
            Some(value) => value,
            None => return false,
        };
        CHILD_PID.with_borrow_mut(|seat| *seat = Some(pid));
        dreamvm_gc::reset_gc_observation();
        let heap = context.scope.test_request_self_minor_gc();
        let forced = heap.is_some();
        let mut counts = COUNTS.get();
        counts.forced_minor = forced;
        counts.forced_heap = heap;
        counts.root_inventory = Some((x, y, other, retained_workspace, young));
        COUNTS.set(counts);
        forced
    }
    pub(super) fn completed(
        plan: Option<[u8; 32]>,
        depth: usize,
        ip: u32,
        pressure: bool,
        reason: u8,
        status: super::Outcome,
        semantic: bool,
    ) {
        let mut counts = COUNTS.get();
        if semantic
            && status == super::Outcome::Continue
            && let (Some(plan), Some(plans)) = (plan, GEN_PLANS.get())
        {
            if plan == plans.client {
                counts.gen_client_steps = counts.gen_client_steps.saturating_add(1);
            }
            if plan == plans.reply {
                counts.gen_reply_steps = counts.gen_reply_steps.saturating_add(1);
            }
            if plans.servers.contains(&plan) {
                counts.gen_server_steps = counts.gen_server_steps.saturating_add(1);
            }
            if plan == plans.callback {
                counts.gen_callback_steps = counts.gen_callback_steps.saturating_add(1);
            }
        }
        if plan == RING_PLAN.get() && status == super::Outcome::Continue {
            counts.ring_steps = counts.ring_steps.saturating_add(1);
        }
        if plan == PARENT_PLAN.get() && status == super::Outcome::Continue {
            counts.parent_steps = counts.parent_steps.saturating_add(1);
        }
        if plan == PARENT_PLAN.get() && status == super::Outcome::BeforeSource {
            counts.parent_helper_before.get_or_insert(ip);
            counts.parent_pressure_on_refusal = pressure;
            counts.parent_refusal_reason = reason;
        }
        if depth > 0 && plan == CHILD_PLAN.get() && status == super::Outcome::Continue {
            counts.linked_child_steps = counts.linked_child_steps.saturating_add(1);
        }
        if depth > 0 && plan == LOOP_PLAN.get() && status == super::Outcome::ReturnRestored {
            counts.restored_calls = counts.restored_calls.saturating_add(1);
        }
        if depth > 0 && plan == CHILD_PLAN.get() && status == super::Outcome::TailReady {
            counts.tail_transfers = counts.tail_transfers.saturating_add(1);
        }
        COUNTS.set(counts);
    }
}
