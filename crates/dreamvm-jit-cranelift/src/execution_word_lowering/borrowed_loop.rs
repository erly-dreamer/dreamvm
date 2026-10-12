//! Source-bound lowering for a complete borrowed native loop.
//!
//! The source plan owns control-flow and alias proofs. This module resolves
//! every recorded site back to the exact instruction in the bound execution
//! view before constructing native code.

use dreamvm_bif_erlang::BifTable;
use dreamvm_interp::{CostModel, StandardCost};
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, InstructionOffset, Label, ModuleValue, Operand, Register,
};
use dreamvm_native_statepoint::{
    BorrowedLoopBif, BorrowedLoopGuard, BorrowedLoopOperand, BorrowedLoopOperation,
    BorrowedLoopPlan, BorrowedLoopRejection, BorrowedLoopSite, BorrowedLoopTarget,
    prepare_borrowed_loop_plan,
};

#[derive(Debug, thiserror::Error)]
pub(crate) enum BorrowedLoopLoweringError {
    #[error(transparent)]
    Source(#[from] BorrowedLoopRejection),
    #[error("borrowed-loop site does not match its bound instruction")]
    Semantic,
    #[error("borrowed-loop decrement is not the canonical static erlang:-/2")]
    BifIdentity,
    #[error("borrowed-loop lowering storage reservation failed")]
    Storage,
}

/// Prepare and bind the source plan used by object lowering.
pub(crate) fn prepare_borrowed_loop_sources(
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &BifTable,
) -> Result<BorrowedLoopPlan, BorrowedLoopLoweringError> {
    let plan = prepare_borrowed_loop_plan(module, function, bifs)?;
    verify_borrowed_loop_sources(module, function, &plan, bifs)?;
    Ok(plan)
}

/// Bind an already prepared source plan to the exact execution instructions.
///
/// The provider owns the plan between admission and object emission. This
/// rechecks only source binding, not plan analysis, when callers need to verify
/// a retained plan against a module.
pub(crate) fn verify_borrowed_loop_sources(
    module: &DreamModule,
    function: &FunctionIr,
    plan: &BorrowedLoopPlan,
    bifs: &BifTable,
) -> Result<(), BorrowedLoopLoweringError> {
    if plan.shape().arity != function.arity
        || plan.shape().frame_slots > 2
        || plan.execution().source.entry != function.entry
        || plan.execution().source.module != module.semantic_identity()
    {
        return Err(BorrowedLoopLoweringError::Semantic);
    }
    let binding = plan
        .execution()
        .bind(module)
        .map_err(|_| BorrowedLoopLoweringError::Semantic)?;
    for (index, site) in plan.sites().iter().copied().enumerate() {
        if site.ordinal as usize != index
            || site.source.function.entry != function.entry
            || site.source.function.module != module.semantic_identity()
        {
            return Err(BorrowedLoopLoweringError::Semantic);
        }
        let instruction = binding
            .resolve_instruction(site.source)
            .ok_or(BorrowedLoopLoweringError::Semantic)?;
        verify_site(module, plan, site, instruction, bifs)?;
    }
    Ok(())
}

fn verify_site(
    module: &DreamModule,
    plan: &BorrowedLoopPlan,
    site: BorrowedLoopSite,
    instruction: &Instruction,
    bifs: &BifTable,
) -> Result<(), BorrowedLoopLoweringError> {
    use BorrowedLoopOperand as OperandFact;
    use BorrowedLoopOperation as Op;
    let fallthrough = || {
        site.source
            .offset
            .index()
            .checked_add(1)
            .map(|offset| target_at(plan, offset))
            .transpose()
    };
    let expected_post_frame = match site.operation {
        BorrowedLoopOperation::Allocate { slots, .. } => dreamvm_ir::FrameState::Open { slots },
        BorrowedLoopOperation::Deallocate { .. } => dreamvm_ir::FrameState::NoFrame,
        _ => site.pre_frame,
    };
    if site.opcode_debit != StandardCost::cost(instruction)
        || site.slot_step_cost != 1
        || !site.poll_before
        || site.post_frame != expected_post_frame
    {
        return Err(BorrowedLoopLoweringError::Semantic);
    }
    let expected = match (site.operation, instruction) {
        (Op::Marker, Instruction::Label { .. } | Instruction::Line { .. }) => {
            check_fallthrough(fallthrough()?, site.success)?;
            site.failure.is_none()
        }
        (
            Op::Move {
                source,
                destination,
                value,
            },
            Instruction::Move { src, dst },
        ) => {
            check_fallthrough(fallthrough()?, site.success)?
                && site.failure.is_none()
                && source == operand_fact(src)
                && destination == *dst
                && value == operand_role(site, source)
                && value != dreamvm_native_statepoint::BorrowedLoopValue::Unknown
                && source_is_initialized(site, source)
        }
        (
            Op::Guard {
                predicate,
                left,
                right,
            },
            Instruction::IsEqExact { fail, a, b },
        ) => {
            predicate == BorrowedLoopGuard::ExactEquality
                && left == operand_fact(a)
                && right == Some(operand_fact(b))
                && source_is_initialized(site, left)
                && right.is_some_and(|operand| source_is_initialized(site, operand))
                && guard_targets(module, plan, site, *fail, fallthrough()?)?
        }
        (
            Op::Guard {
                predicate,
                left,
                right,
            },
            Instruction::IsInteger { fail, src },
        ) => {
            predicate == BorrowedLoopGuard::IsInteger
                && left == operand_fact(src)
                && right.is_none()
                && source_is_initialized(site, left)
                && guard_targets(module, plan, site, *fail, fallthrough()?)?
        }
        (
            Op::Guard {
                predicate,
                left,
                right,
            },
            Instruction::IsGe { fail, a, b },
        ) => {
            predicate == BorrowedLoopGuard::IsGreaterOrEqual
                && left == operand_fact(a)
                && right == Some(operand_fact(b))
                && source_is_initialized(site, left)
                && right.is_some_and(|operand| source_is_initialized(site, operand))
                && guard_targets(module, plan, site, *fail, fallthrough()?)?
        }
        (
            Op::Guard {
                predicate,
                left,
                right,
            },
            Instruction::IsLt { fail, a, b },
        ) => {
            predicate == BorrowedLoopGuard::IsLessThan
                && left == operand_fact(a)
                && right == Some(operand_fact(b))
                && source_is_initialized(site, left)
                && right.is_some_and(|operand| source_is_initialized(site, operand))
                && guard_targets(module, plan, site, *fail, fallthrough()?)?
        }
        (
            Op::Allocate { slots, live },
            Instruction::Allocate {
                stack_need,
                live: instruction_live,
            },
        ) => {
            slots == *stack_need
                && live == *instruction_live
                && (0..live).all(|index| site.initialized.contains(Register::X(index)))
                && site.pre_frame == dreamvm_ir::FrameState::NoFrame
                && site.post_frame == (dreamvm_ir::FrameState::Open { slots })
                && site.failure.is_none()
                && check_fallthrough(fallthrough()?, site.success)?
        }
        (
            Op::CallExt {
                arity,
                module: module_atom,
                function: function_atom,
            },
            Instruction::CallExt {
                arity: instruction_arity,
                dest,
            },
        ) => {
            arity == *instruction_arity
                && arity == dest.arity
                && module_atom == dest.module
                && function_atom == dest.function
                && module.atom_image.get(module_atom).is_some()
                && module.atom_image.get(function_atom).is_some()
                && (0..arity).all(|index| {
                    u16::try_from(index).is_ok_and(|index| {
                        let register = Register::X(index);
                        site.initialized.contains(register)
                            && site.registers_before.value(register)
                                != dreamvm_native_statepoint::BorrowedLoopValue::Unknown
                    })
                })
                && site.failure.is_none()
                && check_fallthrough(fallthrough()?, site.success)?
        }
        (
            Op::SmallSubtract {
                bif: BorrowedLoopBif::ErlangSubtract,
                left,
                right: OperandFact::Literal(ModuleValue::Small(1)),
                destination,
                live,
            },
            Instruction::GcBif2 {
                fail,
                live: instruction_live,
                bif,
                a: Operand::Register(instruction_left),
                b,
                dst,
            },
        ) => {
            let Some(entry) = bifs.entry_view(*bif) else {
                return Err(BorrowedLoopLoweringError::BifIdentity);
            };
            if entry.module != "erlang"
                || entry.function != "-"
                || entry.arity != 2
                || !matches!(entry.cost_model.constant(), Some(2))
            {
                return Err(BorrowedLoopLoweringError::BifIdentity);
            }
            left == *instruction_left
                && matches!(b, Operand::Literal(value) if **value == ModuleValue::Small(1))
                && destination == *dst
                && live == *instruction_live
                && site.initialized.contains(left)
                && site.registers_before.value(left)
                    == dreamvm_native_statepoint::BorrowedLoopValue::Counter
                && guard_targets(module, plan, site, *fail, fallthrough()?)?
        }
        (Op::Deallocate { slots }, Instruction::Deallocate { n }) => {
            slots == *n
                && site.pre_frame == (dreamvm_ir::FrameState::Open { slots })
                && site.post_frame == dreamvm_ir::FrameState::NoFrame
                && site.failure.is_none()
                && check_fallthrough(fallthrough()?, site.success)?
        }
        (
            Op::CallOnly { arity, label },
            Instruction::CallOnly {
                arity: instruction_arity,
                label: instruction_label,
            },
        ) => {
            arity == *instruction_arity
                && label == instruction_label.0
                && site.failure.is_none()
                && (0..arity).all(|index| {
                    u16::try_from(index).is_ok_and(|index| {
                        let register = Register::X(index);
                        site.initialized.contains(register)
                            && plan.tail_arguments().get(index as usize).copied()
                                == Some(site.registers_before.value(register))
                    })
                })
                && check_label_target(module, plan, site.success, *instruction_label)?
        }
        (Op::Return, Instruction::Return) => {
            site.success.is_none()
                && site.failure.is_none()
                && site.initialized.contains(Register::X(0))
        }
        _ => false,
    };
    if expected {
        Ok(())
    } else {
        Err(BorrowedLoopLoweringError::Semantic)
    }
}

fn operand_fact(operand: &Operand) -> BorrowedLoopOperand {
    match operand {
        Operand::Register(register) => BorrowedLoopOperand::Register(*register),
        Operand::Literal(value) => BorrowedLoopOperand::Literal(**value),
    }
}

fn operand_role(
    site: BorrowedLoopSite,
    operand: BorrowedLoopOperand,
) -> dreamvm_native_statepoint::BorrowedLoopValue {
    use dreamvm_native_statepoint::BorrowedLoopValue;
    match operand {
        BorrowedLoopOperand::Register(register) => site.registers_before.value(register),
        BorrowedLoopOperand::Literal(value) => BorrowedLoopValue::Literal(value),
        BorrowedLoopOperand::Other => BorrowedLoopValue::Unknown,
    }
}

fn target_at(
    plan: &BorrowedLoopPlan,
    offset: usize,
) -> Result<BorrowedLoopTarget, BorrowedLoopLoweringError> {
    let execution_range = plan.execution().instruction_range();
    let offset = InstructionOffset::new(offset);
    if !execution_range.contains(&offset) {
        return Ok(BorrowedLoopTarget::OriginalExit);
    }
    plan.sites()
        .iter()
        .find(|site| site.source.offset == offset)
        .map(|site| BorrowedLoopTarget::Site(site.ordinal))
        .ok_or(BorrowedLoopLoweringError::Semantic)
}

fn target_label(
    module: &DreamModule,
    plan: &BorrowedLoopPlan,
    label: Label,
) -> Result<BorrowedLoopTarget, BorrowedLoopLoweringError> {
    let offset = module
        .label_offsets
        .get(&label)
        .copied()
        .ok_or(BorrowedLoopLoweringError::Semantic)?;
    target_at(plan, offset)
}

fn check_label_target(
    module: &DreamModule,
    plan: &BorrowedLoopPlan,
    actual: Option<BorrowedLoopTarget>,
    label: Label,
) -> Result<bool, BorrowedLoopLoweringError> {
    Ok(actual == Some(target_label(module, plan, label)?))
}

fn guard_targets(
    module: &DreamModule,
    plan: &BorrowedLoopPlan,
    site: BorrowedLoopSite,
    failure_label: Label,
    expected_success: Option<BorrowedLoopTarget>,
) -> Result<bool, BorrowedLoopLoweringError> {
    let expected_failure = if failure_label == Label::NO_FAIL {
        None
    } else {
        Some(target_label(module, plan, failure_label)?)
    };
    let failure_matches = match (site.failure, expected_failure) {
        (Some(actual), Some(expected)) => actual == expected,
        (None, None | Some(BorrowedLoopTarget::OriginalExit)) => {
            // Function-clause failures are normalized by the IR analyzer to
            // an exception exit with no local target. The emitter must retain
            // that outcome by retiring at the original source on failure.
            has_analyzed_exception_escape(plan, site.source)
        }
        _ => false,
    };
    Ok(site.success == expected_success && failure_matches)
}

fn has_analyzed_exception_escape(
    plan: &BorrowedLoopPlan,
    source: dreamvm_ir::InstructionSource,
) -> bool {
    let Some(node) = plan
        .execution()
        .instructions()
        .iter()
        .find(|node| node.source == source)
    else {
        return false;
    };
    let mut exception_escapes = 0;
    let mut branch_failures = 0;
    for action in node.actions() {
        if action.source.source() != source
            || action.source.subsite() != dreamvm_ir::InstructionSubsite::Instruction
        {
            return false;
        }
        match &action.kind {
            dreamvm_ir::ControlFlowEdgeKind::ExceptionEscape if action.target.is_none() => {
                exception_escapes += 1;
            }
            dreamvm_ir::ControlFlowEdgeKind::BranchFailure => branch_failures += 1,
            _ => {}
        }
    }
    exception_escapes == 1 && branch_failures == 0
}

fn check_fallthrough(
    expected: Option<BorrowedLoopTarget>,
    actual: Option<BorrowedLoopTarget>,
) -> Result<bool, BorrowedLoopLoweringError> {
    Ok(expected == actual)
}

fn source_is_initialized(site: BorrowedLoopSite, operand: BorrowedLoopOperand) -> bool {
    match operand {
        BorrowedLoopOperand::Register(register) => site.initialized.contains(register),
        BorrowedLoopOperand::Literal(_) => true,
        BorrowedLoopOperand::Other => false,
    }
}
