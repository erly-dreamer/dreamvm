//! One lexical tuple loan for adjacent original projection instructions.

use super::*;
use dreamvm_process::ResidentInstructionAction;

#[allow(
    clippy::large_enum_variant,
    reason = "retain the original move-only instruction error"
)]
pub(super) enum ProjectionWalk {
    Declined,
    Continue {
        ip: usize,
        steps: u32,
    },
    Action {
        ip: usize,
        steps: u32,
        action: ResidentInstructionAction,
    },
    Error {
        ip: usize,
        steps: u32,
        error: InterpError,
    },
}

/// The first source has already passed the original debit and preflight.
/// Later sources stop before their original preflight whenever the loan cannot
/// safely proceed; the caller settles those boundaries after the loan closes.
#[allow(
    clippy::too_many_arguments,
    reason = "the original accounting and lexical owners remain explicit"
)]
pub(super) fn walk(
    process: &mut ProcessImpl,
    context: &mut ProcessBifCtx<'_, '_>,
    module: &ExecutionModuleDispatchBorrow,
    start: usize,
    mut steps: u32,
    preemptible: bool,
    #[cfg(feature = "test-observability")] native: bool,
    mut qualify_next: impl FnMut(&ProcessImpl, usize) -> bool,
) -> ProjectionWalk {
    let Some(Instruction::GetTupleElement {
        src: Operand::Register(root),
        dst,
        ..
    }) = module.instructions.get(start)
    else {
        return ProjectionWalk::Declined;
    };
    let Some(Instruction::GetTupleElement {
        src: Operand::Register(next_root),
        ..
    }) = start
        .checked_add(1)
        .and_then(|ip| module.instructions.get(ip))
    else {
        return ProjectionWalk::Declined;
    };
    if root != next_root || dst == root || context.term_context.is_none() {
        return ProjectionWalk::Declined;
    }
    let root = *root;
    #[cfg(feature = "test-observability")]
    let watched =
        super::adjacent_projection_observation::matches(module.semantic_identity(), start);
    #[cfg(feature = "test-observability")]
    super::adjacent_projection_observation::begin(watched, native, steps, process.fcalls);
    let first_destination = match process.reserve_operand_destination(*dst) {
        Ok(destination) => destination,
        Err(error) => {
            return ProjectionWalk::Error {
                ip: start,
                steps,
                error,
            };
        }
    };
    let Some(first_next) = start.checked_add(1) else {
        return ProjectionWalk::Error {
            ip: start,
            steps,
            error: TupleElementProjectionFailure::DestinationReservation.into(),
        };
    };
    let source = match root {
        Register::X(index) => {
            let index = usize::from(index);
            if let Some(word) = process.x_regs.get(index) {
                *word
            } else if index < X_REG_COUNT {
                process.nil_word
            } else {
                return ProjectionWalk::Error {
                    ip: start,
                    steps,
                    error: InterpError::RegisterOutOfBounds { reg: root },
                };
            }
        }
        Register::Y(index) => {
            let index = usize::from(index);
            if index >= process.y_top {
                return ProjectionWalk::Error {
                    ip: start,
                    steps,
                    error: InterpError::RegisterOutOfBounds { reg: root },
                };
            }
            process.y_stack[process.y_top - 1 - index]
        }
    };
    let terms = context.term_context.expect("the term lender was checked");
    let resident_ops = &mut context.resident_ops;
    let mut first_destination = Some(first_destination);
    let mut result = None;
    let read = terms.with_term_ref(source, &mut |term| {
        let projected = term.with_tuple(|tuple| {
            let mut ip = start;
            loop {
                let Instruction::GetTupleElement { index, dst, .. } = &module.instructions[ip]
                else {
                    unreachable!("the next original projection is checked before entry")
                };
                let (destination, next) = if ip == start {
                    (
                        first_destination
                            .take()
                            .expect("first destination is used once"),
                        first_next,
                    )
                } else {
                    let destination = match process.reserve_operand_destination(*dst) {
                        Ok(destination) => destination,
                        Err(error) => return ProjectionWalk::Error { ip, steps, error },
                    };
                    let Some(next) = ip.checked_add(1) else {
                        return ProjectionWalk::Error {
                            ip,
                            steps,
                            error: TupleElementProjectionFailure::DestinationReservation.into(),
                        };
                    };
                    (destination, next)
                };
                let mut output = process.nil_word;
                if let Err(error) = tuple.project_element_into(*index as usize, &mut output) {
                    let error = match error {
                        dreamvm_term::RegionSetTermProjectionRejection::TupleIndexOutOfBounds {
                            ..
                        } => ProcessImpl::tuple_element_source_error(true),
                        _ => InterpError::MalformedLexicalOperand,
                    };
                    return ProjectionWalk::Error { ip, steps, error };
                }
                process.commit_tuple_element_projection(
                    PreparedTupleElementProjectionTarget {
                        continuation_ip: next,
                        prepared_destination: destination,
                        _thread_bound: core::marker::PhantomData,
                    },
                    output,
                );
                #[cfg(feature = "test-observability")]
                super::adjacent_projection_observation::field(watched, native);
                let action = resident_ops.take_instruction_action(preemptible);
                if action != ResidentInstructionAction::Continue {
                    return ProjectionWalk::Action {
                        ip: next,
                        steps,
                        action,
                    };
                }
                if *dst == root {
                    return ProjectionWalk::Continue { ip: next, steps };
                }
                let Some(Instruction::GetTupleElement {
                    src: Operand::Register(next_root),
                    ..
                }) = module.instructions.get(next)
                else {
                    return ProjectionWalk::Continue { ip: next, steps };
                };
                #[cfg(feature = "test-observability")]
                if super::adjacent_projection_observation::stop_after_field(
                    watched,
                    native,
                    next,
                    steps,
                    process.fcalls,
                    match *dst {
                        Register::X(index) => {
                            process.x_regs.get(usize::from(index)).copied() == Some(output)
                        }
                        Register::Y(index) => {
                            process
                                .y_top
                                .checked_sub(1 + usize::from(index))
                                .and_then(|slot| process.y_stack.get(slot))
                                .copied()
                                == Some(output)
                        }
                    },
                ) {
                    return ProjectionWalk::Continue { ip: next, steps };
                }
                #[cfg(feature = "test-observability")]
                if dispatch_observation::all_slow() {
                    return ProjectionWalk::Continue { ip: next, steps };
                }
                if *next_root != root
                    // Projection has no dynamic cost override. If its authored
                    // cost changes, let the original preflight charge it.
                    || LatencyPolicy::cost(&module.instructions[next]) != 0
                    || process.gates.bits() != 0
                    || !qualify_next(process, next)
                    || (preemptible
                        && LatencyPolicy::ALLOW_PREEMPTION
                        && (steps.saturating_add(1) >= SLOT_STEP_CAP
                            || dreamvm_gc::young_alloc_pressure()))
                {
                    return ProjectionWalk::Continue { ip: next, steps };
                }
                process.gates.expire_debugger_x_context();
                steps = steps.saturating_add(1);
                #[cfg(feature = "test-observability")]
                dispatch_observation::note_instruction();
                ip = next;
            }
        });
        result = Some(match projected {
            Ok(Some(result)) => result,
            Ok(None) => ProjectionWalk::Error {
                ip: start,
                steps,
                error: ProcessImpl::tuple_element_source_error(false),
            },
            Err(_) => ProjectionWalk::Error {
                ip: start,
                steps,
                error: InterpError::MalformedLexicalOperand,
            },
        });
    });
    if read.is_err() {
        return ProjectionWalk::Error {
            ip: start,
            steps,
            error: InterpError::MalformedLexicalOperand,
        };
    }
    let result = result.expect("the original tuple read invokes its callback once");
    #[cfg(feature = "test-observability")]
    if let ProjectionWalk::Continue { ip, .. } = &result {
        super::adjacent_projection_observation::terminal(watched, native, *ip);
    }
    result
}
