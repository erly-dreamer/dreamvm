//! Per-instruction register transfers, clobbers, and call-target classification.

use erly_symbols::Mfa;

use crate::{BsStartMode, DreamModule, Instruction, Label};

use super::types::{
    CallTarget, FloatRegisterClobber, FrameTransfer, LogicalRegisterTransfer, XRegisterClobber,
};
use super::visitors::{bs_match_live, timeout_can_raise};

pub(super) fn success_transfer(instruction: &Instruction) -> LogicalRegisterTransfer {
    let mut term_definitions = Vec::new();
    instruction.visit_term_register_defs(&mut |register| term_definitions.push(register));
    let mut float_definitions = Vec::new();
    instruction.visit_float_register_defs(&mut |register| float_definitions.push(register));
    LogicalRegisterTransfer {
        term_definitions: term_definitions.into_boxed_slice(),
        float_definitions: float_definitions.into_boxed_slice(),
        x_clobber: success_x_clobber(instruction),
        float_clobber: success_float_clobber(instruction),
        frame: success_frame_transfer(instruction),
    }
}

pub(super) fn failure_transfer(instruction: &Instruction) -> LogicalRegisterTransfer {
    LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: failure_x_clobber(instruction),
        float_clobber: FloatRegisterClobber::Preserve,
        frame: FrameTransfer::Preserve,
    }
}

pub(super) fn empty_transfer() -> LogicalRegisterTransfer {
    LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: XRegisterClobber::Preserve,
        float_clobber: FloatRegisterClobber::Preserve,
        frame: FrameTransfer::Preserve,
    }
}

fn success_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
            XRegisterClobber::From(u32::from(*live))
        }
        Instruction::TestHeap { live, .. }
        | Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::PutRecord { live, .. }
        | Instruction::PutMapAssoc { live, .. }
        | Instruction::PutMapExact { live, .. }
        | Instruction::BsGetTail { live, .. }
        | Instruction::BsGetInteger2 { live, .. }
        | Instruction::BsGetFloat2 { live, .. }
        | Instruction::BsGetBinary2 { live, .. }
        | Instruction::BsGetPosition { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
            live,
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
            live,
            ..
        } => XRegisterClobber::From(*live),
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Resume,
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Resume,
            ..
        } => XRegisterClobber::Preserve,
        Instruction::BsMatch { commands, .. } => commands
            .iter()
            .filter_map(bs_match_live)
            .min()
            .map_or(XRegisterClobber::Preserve, XRegisterClobber::From),
        Instruction::BuildStacktrace => XRegisterClobber::From(1),
        Instruction::TryCase { .. } => XRegisterClobber::From(3),
        _ if clobbers_caller_state(instruction) => XRegisterClobber::From(0),
        _ => XRegisterClobber::Preserve,
    }
}

fn failure_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        _ => XRegisterClobber::Preserve,
    }
}

fn success_float_clobber(instruction: &Instruction) -> FloatRegisterClobber {
    if clobbers_caller_state(instruction) {
        FloatRegisterClobber::All
    } else {
        FloatRegisterClobber::Preserve
    }
}

/// Calls and other transfers that hand the callee every X and float register.
fn clobbers_caller_state(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Call { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::NifStartBifIntercept { .. }
            | Instruction::Send
            | Instruction::BsInitWritable
            | Instruction::RawRaise
    )
}

pub(super) fn exceptional_x_clobber(instruction: &Instruction) -> XRegisterClobber {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => XRegisterClobber::From(0),
        Instruction::GcBif1 { live, .. }
        | Instruction::GcBif2 { live, .. }
        | Instruction::GcBif3 { live, .. }
        | Instruction::BsCreateBin { live, .. } => XRegisterClobber::From(*live),
        _ => XRegisterClobber::Preserve,
    }
}

pub(super) fn exceptional_float_clobber(instruction: &Instruction) -> FloatRegisterClobber {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => FloatRegisterClobber::All,
        _ => FloatRegisterClobber::Preserve,
    }
}

fn success_frame_transfer(instruction: &Instruction) -> FrameTransfer {
    match instruction {
        Instruction::Allocate { stack_need, .. } | Instruction::AllocateHeap { stack_need, .. } => {
            FrameTransfer::Open { slots: *stack_need }
        }
        Instruction::Deallocate { n } => FrameTransfer::Close { slots: *n },
        Instruction::Trim { words, remaining } => FrameTransfer::Trim {
            words: *words,
            remaining: *remaining,
        },
        Instruction::CallFunLast { dealloc, .. }
        | Instruction::CallFun2Last { dealloc, .. }
        | Instruction::ApplyLast { dealloc, .. } => FrameTransfer::Close { slots: *dealloc },
        _ => FrameTransfer::Preserve,
    }
}

pub(super) fn runtime_completion_edge(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::GcBif1 { .. }
            | Instruction::GcBif2 { .. }
            | Instruction::GcBif3 { .. }
            | Instruction::Bif1 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::Send
            | Instruction::BsInitWritable
            | Instruction::RawRaise
    )
}

pub(super) fn instruction_may_raise(module: &DreamModule, instruction: &Instruction) -> bool {
    match instruction {
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::Fconv { .. }
        | Instruction::RawRaise => true,
        Instruction::WaitTimeout { timeout, .. } => timeout_can_raise(Some(module), timeout),
        _ => false,
    }
}

pub(super) fn branch_fail_label(instruction: &Instruction) -> Label {
    match instruction {
        Instruction::IsEqExact { fail, .. }
        | Instruction::IsGe { fail, .. }
        | Instruction::IsLt { fail, .. }
        | Instruction::IsInteger { fail, .. }
        | Instruction::IsAtom { fail, .. }
        | Instruction::GcBif2 { fail, .. }
        | Instruction::GcBif1 { fail, .. }
        | Instruction::GcBif3 { fail, .. }
        | Instruction::Bif2 { fail, .. }
        | Instruction::Bif1 { fail, .. }
        | Instruction::Bif3 { fail, .. }
        | Instruction::IsTaggedTuple { fail, .. }
        | Instruction::IsPid { fail, .. }
        | Instruction::IsList { fail, .. }
        | Instruction::IsNil { fail, .. }
        | Instruction::IsAnyNativeRecord { fail, .. }
        | Instruction::IsNativeRecord { fail, .. }
        | Instruction::GetRecordElements { fail, .. }
        | Instruction::IsRecordAccessible { fail, .. }
        | Instruction::GetRecordField { fail, .. }
        | Instruction::PutRecord { fail, .. }
        | Instruction::LoopRec { fail, .. }
        | Instruction::GetMapElements { fail, .. }
        | Instruction::HasMapFields { fail, .. }
        | Instruction::PutMapAssoc { fail, .. }
        | Instruction::PutMapExact { fail, .. }
        | Instruction::IsMap { fail, .. }
        | Instruction::IsTuple { fail, .. }
        | Instruction::IsNonemptyList { fail, .. }
        | Instruction::TestArity { fail, .. }
        | Instruction::BsMatch { fail, .. }
        | Instruction::BsSkipBits2 { fail, .. }
        | Instruction::BsTestTail2 { fail, .. }
        | Instruction::BsMatchString { fail, .. }
        | Instruction::BsGetInteger2 { fail, .. }
        | Instruction::BsGetFloat2 { fail, .. }
        | Instruction::BsGetBinary2 { fail, .. }
        | Instruction::BsCreateBin { fail, .. }
        | Instruction::BsGetUtf8 { fail, .. }
        | Instruction::BsGetUtf16 { fail, .. }
        | Instruction::BsGetUtf32 { fail, .. }
        | Instruction::BsSkipUtf8 { fail, .. }
        | Instruction::BsSkipUtf16 { fail, .. }
        | Instruction::BsSkipUtf32 { fail, .. }
        | Instruction::Fadd { fail, .. }
        | Instruction::Fsub { fail, .. }
        | Instruction::Fmul { fail, .. }
        | Instruction::Fdiv { fail, .. }
        | Instruction::Fnegate { fail, .. }
        | Instruction::IsNeExact { fail, .. }
        | Instruction::IsEq { fail, .. }
        | Instruction::IsNe { fail, .. }
        | Instruction::IsFloat { fail, .. }
        | Instruction::IsNumber { fail, .. }
        | Instruction::IsReference { fail, .. }
        | Instruction::IsPort { fail, .. }
        | Instruction::IsBinary { fail, .. }
        | Instruction::IsFunction { fail, .. }
        | Instruction::IsFunction2 { fail, .. }
        | Instruction::IsBoolean { fail, .. }
        | Instruction::IsBitstring { fail, .. } => *fail,
        Instruction::BsStartMatch4 {
            mode: BsStartMode::Branch(fail),
            ..
        }
        | Instruction::BsStartMatch3 {
            mode: BsStartMode::Branch(fail),
            ..
        } => *fail,
        _ => unreachable!("InstructionFlow::Branch must carry one failure label"),
    }
}

pub(super) fn call_target(
    module: &DreamModule,
    instruction: &Instruction,
    containing_function: &Mfa,
) -> CallTarget {
    match instruction {
        Instruction::Call { arity, label } | Instruction::CallOnly { arity, label } => {
            CallTarget::Local {
                label: *label,
                arity: *arity,
            }
        }
        Instruction::CallExt { dest, .. } | Instruction::CallExtOnly { dest, .. } => {
            CallTarget::External {
                target: Mfa::new(
                    module.own_atom(dest.module).clone(),
                    module.own_atom(dest.function).clone(),
                    dest.arity,
                ),
            }
        }
        Instruction::NifStartBifIntercept { .. } => CallTarget::Bif {
            target: containing_function.clone(),
        },
        Instruction::CallFun { arity }
        | Instruction::CallFun2 { arity, .. }
        | Instruction::CallFunLast { arity, .. }
        | Instruction::CallFun2Last { arity, .. } => CallTarget::Fun { arity: *arity },
        Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => {
            CallTarget::Apply { arity: *arity }
        }
        _ => unreachable!("call flow must name a call target"),
    }
}
