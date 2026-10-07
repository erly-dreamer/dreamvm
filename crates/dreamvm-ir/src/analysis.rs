//! Allocation-free semantic facts for lowered instructions.

use std::ops::Range;

use crate::{
    BsConstructSegment, BsMatchCommand, BsStartMode, DreamModule, FReg, FunctionIr, Instruction,
    Operand, Register,
};

/// The normal control-flow shape of one lowered instruction.
///
/// Exception propagation is not an effect edge here. `Raise` is reserved for
/// instructions whose only normal outcome is raising; instructions that may
/// either fall through or raise retain their normal flow classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstructionFlow {
    /// Continue at the next instruction.
    FallThrough,
    /// Continue at the next instruction or take the instruction's conditional
    /// alternate outcome. The alternate may be a concrete label or the
    /// `NO_FAIL` raise sentinel.
    Branch,
    /// Continue only at one of the instruction's labels.
    Jump,
    /// Call a function and resume at the next instruction when it returns.
    Call,
    /// Transfer to a callee without returning to the following instruction.
    TailCall,
    /// Return to the current continuation.
    Return,
    /// Raise an exception without a normal successor.
    Raise,
    /// Suspend and resume at an instruction label, possibly with an immediate
    /// fall-through path.
    Suspend,
}

/// One function and its canonical executable instruction range.
///
/// The range begins at the function entry label and excludes the following
/// function's leading info label, line marker, and `FuncInfo` prologue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FunctionInstructionRange<'a> {
    /// Function described by this range.
    pub function: &'a FunctionIr,
    /// Half-open offsets into [`DreamModule::instructions`].
    pub instructions: Range<usize>,
}

fn visit_operand(operand: &Operand, visit: &mut impl FnMut(Register)) {
    if let Operand::Register(register) = operand {
        visit(*register);
    }
}

fn visit_x_extent(extent: u32, visit: &mut impl FnMut(Register)) {
    for index in 0..extent {
        let Ok(index) = u16::try_from(index) else {
            debug_assert!(false, "lowered X-register extent exceeds u16");
            break;
        };
        visit(Register::X(index));
    }
}

fn visit_bs_construct_uses(segment: &BsConstructSegment, visit: &mut impl FnMut(Register)) {
    match segment {
        BsConstructSegment::Integer { size, value, .. }
        | BsConstructSegment::Float { size, value, .. } => {
            visit_operand(size, visit);
            visit_operand(value, visit);
        }
        BsConstructSegment::Binary { size, value, .. } => {
            if let Some(size) = size {
                visit_operand(size, visit);
            }
            visit_operand(value, visit);
        }
        BsConstructSegment::Utf8 { value, .. }
        | BsConstructSegment::Utf16 { value, .. }
        | BsConstructSegment::Utf32 { value, .. }
        | BsConstructSegment::Append { value, .. } => visit_operand(value, visit),
        BsConstructSegment::String { .. } => {}
    }
}

fn visit_bs_match_defs(command: &BsMatchCommand, visit: &mut impl FnMut(Register)) {
    match command {
        BsMatchCommand::Integer { dst, .. }
        | BsMatchCommand::Binary { dst, .. }
        | BsMatchCommand::GetTail { dst, .. }
        | BsMatchCommand::Utf8 { dst, .. }
        | BsMatchCommand::Utf16 { dst, .. }
        | BsMatchCommand::Utf32 { dst, .. } => visit(*dst),
        BsMatchCommand::NeverMatches
        | BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => {}
    }
}

impl Instruction {
    /// Visit every term register whose current value this instruction may read.
    ///
    /// This includes operands not stored as `Register` fields: X argument
    /// extents for calls and applies, the `send` and return conventions, and
    /// zero-operand instructions with register conventions. GC `live` hints
    /// are not semantic reads and are deliberately excluded. A register used
    /// more than once is visited more than once.
    pub fn visit_term_register_uses(&self, visit: &mut impl FnMut(Register)) {
        match self {
            Instruction::Move { src, .. }
            | Instruction::IsInteger { src, .. }
            | Instruction::IsAtom { src, .. }
            | Instruction::SelectVal { src, .. }
            | Instruction::GetTupleElement { src, .. }
            | Instruction::IsTaggedTuple { src, .. }
            | Instruction::IsPid { src, .. }
            | Instruction::IsList { src, .. }
            | Instruction::IsNil { src, .. }
            | Instruction::IsAnyNativeRecord { src, .. }
            | Instruction::CaseEnd { src }
            | Instruction::GetHd { src, .. }
            | Instruction::GetTl { src, .. }
            | Instruction::GetList { src, .. }
            | Instruction::IsMap { src, .. }
            | Instruction::IsTuple { src, .. }
            | Instruction::SelectTupleArity { src, .. }
            | Instruction::IsNonemptyList { src, .. }
            | Instruction::BadRecord { src }
            | Instruction::TestArity { src, .. }
            | Instruction::Fconv { src, .. }
            | Instruction::FmoveToFReg { src, .. }
            | Instruction::IsFloat { src, .. }
            | Instruction::IsNumber { src, .. }
            | Instruction::IsReference { src, .. }
            | Instruction::IsPort { src, .. }
            | Instruction::IsBinary { src, .. }
            | Instruction::IsFunction { src, .. }
            | Instruction::IsBoolean { src, .. }
            | Instruction::Badmatch { src }
            | Instruction::IsBitstring { src, .. }
            | Instruction::TryCaseEnd { src } => visit_operand(src, visit),

            Instruction::IsEqExact { a, b, .. }
            | Instruction::IsGe { a, b, .. }
            | Instruction::IsLt { a, b, .. }
            | Instruction::Bif2 { a, b, .. }
            | Instruction::IsNeExact { a, b, .. }
            | Instruction::IsEq { a, b, .. }
            | Instruction::IsNe { a, b, .. } => {
                visit_operand(a, visit);
                visit_operand(b, visit);
            }
            Instruction::GcBif2 { a, b, .. } => {
                visit_operand(a, visit);
                visit_operand(b, visit);
            }
            Instruction::GcBif1 { a, .. } => visit_operand(a, visit),
            Instruction::GcBif3 { a, b, c, .. } => {
                visit_operand(a, visit);
                visit_operand(b, visit);
                visit_operand(c, visit);
            }
            Instruction::Bif1 { a, .. } => visit_operand(a, visit),
            Instruction::Bif3 { a, b, c, .. } => {
                visit_operand(a, visit);
                visit_operand(b, visit);
                visit_operand(c, visit);
            }
            Instruction::PutList { head, tail, .. } => {
                visit_operand(head, visit);
                visit_operand(tail, visit);
            }
            Instruction::PutTuple { elements, .. } => {
                for element in elements {
                    visit_operand(element, visit);
                }
            }
            Instruction::IsNativeRecord {
                rec, module, name, ..
            } => {
                visit_operand(rec, visit);
                visit_operand(module, visit);
                visit_operand(name, visit);
            }
            Instruction::GetRecordElements { rec, elements, .. } => {
                visit_operand(rec, visit);
                for (field, _) in elements {
                    visit_operand(field, visit);
                }
            }
            Instruction::IsRecordAccessible { rec, scope, .. } => {
                visit_operand(rec, visit);
                visit_operand(scope, visit);
            }
            Instruction::GetRecordField { rec, id, field, .. } => {
                visit_operand(rec, visit);
                visit_operand(id, visit);
                visit_operand(field, visit);
            }
            Instruction::PutRecord {
                id, src, updates, ..
            } => {
                visit_operand(id, visit);
                visit_operand(src, visit);
                for (field, value) in updates {
                    visit_operand(field, visit);
                    visit_operand(value, visit);
                }
            }
            Instruction::Swap { a, b } => {
                visit(*a);
                visit(*b);
            }
            Instruction::Send => {
                visit(Register::X(0));
                visit(Register::X(1));
            }
            Instruction::GetMapElements { src, pairs, .. } => {
                visit_operand(src, visit);
                for (key, _) in pairs {
                    visit_operand(key, visit);
                }
            }
            Instruction::HasMapFields { src, keys, .. } => {
                visit_operand(src, visit);
                for key in keys {
                    visit_operand(key, visit);
                }
            }
            Instruction::PutMapAssoc { src, pairs, .. }
            | Instruction::PutMapExact { src, pairs, .. } => {
                visit_operand(src, visit);
                for (key, value) in pairs {
                    visit_operand(key, visit);
                    visit_operand(value, visit);
                }
            }
            Instruction::UpdateRecord { src, updates, .. } => {
                visit_operand(src, visit);
                for (_, value) in updates {
                    visit_operand(value, visit);
                }
            }
            Instruction::WaitTimeout { timeout, .. } => visit_operand(timeout, visit),
            Instruction::CatchEnd { .. } => {
                visit_x_extent(4, visit);
            }
            Instruction::TryCase { .. } => visit(Register::X(3)),
            Instruction::Raise { trace, reason } => {
                visit_operand(trace, visit);
                visit_operand(reason, visit);
            }
            Instruction::MakeFun3(args) => {
                for operand in &args.env {
                    visit_operand(operand, visit);
                }
            }
            Instruction::Call { arity, .. }
            | Instruction::CallOnly { arity, .. }
            | Instruction::CallExt { arity, .. }
            | Instruction::CallExtOnly { arity, .. }
            | Instruction::NifStartBifIntercept { arity, .. } => visit_x_extent(*arity, visit),
            Instruction::CallFun { arity } | Instruction::CallFunLast { arity, .. } => {
                visit_x_extent(arity.saturating_add(1), visit);
            }
            Instruction::CallFun2 { arity, fun_reg, .. }
            | Instruction::CallFun2Last { arity, fun_reg, .. } => {
                visit_x_extent(*arity, visit);
                visit(*fun_reg);
            }
            Instruction::Apply { arity } | Instruction::ApplyLast { arity, .. } => {
                visit_x_extent(arity.saturating_add(2), visit);
            }
            Instruction::Return => visit(Register::X(0)),
            Instruction::RecvMarkerBind { marker, reference } => {
                visit(*marker);
                visit(*reference);
            }
            Instruction::RecvMarkerClear { reference }
            | Instruction::RecvMarkerUse { reference } => visit(*reference),
            Instruction::BsStartMatch4 { src, .. }
            | Instruction::BsGetTail { src, .. }
            | Instruction::BsStartMatch3 { src, .. } => visit_operand(src, visit),
            Instruction::BsMatch { ctx, .. } => visit_operand(ctx, visit),
            Instruction::BsSkipBits2 { ms, size, .. } => {
                visit_operand(ms, visit);
                visit_operand(size, visit);
            }
            Instruction::BsTestTail2 { ms, .. }
            | Instruction::BsMatchString { ms, .. }
            | Instruction::BsGetUtf8 { ms, .. }
            | Instruction::BsGetUtf16 { ms, .. }
            | Instruction::BsGetUtf32 { ms, .. }
            | Instruction::BsSkipUtf8 { ms, .. }
            | Instruction::BsSkipUtf16 { ms, .. }
            | Instruction::BsSkipUtf32 { ms, .. } => visit_operand(ms, visit),
            Instruction::BsGetInteger2 { ms, size, .. }
            | Instruction::BsGetFloat2 { ms, size, .. }
            | Instruction::BsGetBinary2 { ms, size, .. } => {
                visit_operand(ms, visit);
                visit_operand(size, visit);
            }
            Instruction::BsGetPosition { ctx, .. } => visit_operand(ctx, visit),
            Instruction::BsSetPosition { ctx, pos } => {
                visit_operand(ctx, visit);
                visit_operand(pos, visit);
            }
            Instruction::BsCreateBin { segments, .. } => {
                for segment in segments {
                    visit_bs_construct_uses(segment, visit);
                }
            }
            Instruction::BsInitWritable | Instruction::BuildStacktrace => {
                visit(Register::X(0));
            }
            Instruction::RawRaise => visit_x_extent(3, visit),
            Instruction::IsFunction2 { src, arity, .. } => {
                visit_operand(src, visit);
                visit_operand(arity, visit);
            }
            Instruction::Trim { words, remaining } => {
                for index in 0..*remaining {
                    visit(Register::Y(index.saturating_add(*words)));
                }
            }

            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Allocate { .. }
            | Instruction::AllocateHeap { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Bif0 { .. }
            | Instruction::TestHeap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::LoopRec { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::RemoveMessage
            | Instruction::Wait { .. }
            | Instruction::Jump { .. }
            | Instruction::Timeout
            | Instruction::Catch { .. }
            | Instruction::Try { .. }
            | Instruction::TryEnd { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::FmoveFromFReg { .. }
            | Instruction::Fadd { .. }
            | Instruction::Fsub { .. }
            | Instruction::Fmul { .. }
            | Instruction::Fdiv { .. }
            | Instruction::Fnegate { .. }
            | Instruction::IfEnd => {}
        }
    }

    /// Visit every term register to which this instruction may write a value.
    ///
    /// This includes calling-convention results and concrete invalid-value
    /// writes. In particular, `send` writes the message result to X(0) and an
    /// invalid value to X(1), while returning calls write their result to X(0).
    /// Caller-saved register invalidation is not a write performed by the
    /// instruction and is deliberately outside this visitor. Frame exits are
    /// likewise lifetime changes rather than writes. A liveness pass must
    /// combine these definitions with separate clobber and frame-shape facts.
    pub fn visit_term_register_defs(&self, visit: &mut impl FnMut(Register)) {
        match self {
            Instruction::Move { dst, .. }
            | Instruction::GcBif2 { dst, .. }
            | Instruction::GcBif1 { dst, .. }
            | Instruction::GcBif3 { dst, .. }
            | Instruction::Bif2 { dst, .. }
            | Instruction::Bif1 { dst, .. }
            | Instruction::Bif3 { dst, .. }
            | Instruction::Bif0 { dst, .. }
            | Instruction::PutList { dst, .. }
            | Instruction::PutTuple { dst, .. }
            | Instruction::GetTupleElement { dst, .. }
            | Instruction::GetRecordField { dst, .. }
            | Instruction::PutRecord { dst, .. }
            | Instruction::LoopRec { dst, .. }
            | Instruction::GetHd { dst, .. }
            | Instruction::GetTl { dst, .. }
            | Instruction::PutMapAssoc { dst, .. }
            | Instruction::PutMapExact { dst, .. }
            | Instruction::UpdateRecord { dst, .. }
            | Instruction::RecvMarkerReserve { dst }
            | Instruction::BsStartMatch4 { dst, .. }
            | Instruction::BsGetTail { dst, .. }
            | Instruction::BsGetInteger2 { dst, .. }
            | Instruction::BsGetFloat2 { dst, .. }
            | Instruction::BsGetBinary2 { dst, .. }
            | Instruction::BsStartMatch3 { dst, .. }
            | Instruction::BsGetPosition { dst, .. }
            | Instruction::BsCreateBin { dst, .. }
            | Instruction::BsGetUtf8 { dst, .. }
            | Instruction::BsGetUtf16 { dst, .. }
            | Instruction::BsGetUtf32 { dst, .. }
            | Instruction::FmoveFromFReg { dst, .. } => visit(*dst),
            Instruction::MakeFun3(args) => visit(args.dst),
            Instruction::GetList { hd, tl, .. } => {
                visit(*hd);
                visit(*tl);
            }
            Instruction::GetRecordElements { elements, .. }
            | Instruction::GetMapElements {
                pairs: elements, ..
            } => {
                for (_, dst) in elements {
                    visit(*dst);
                }
            }
            Instruction::Swap { a, b } => {
                visit(*a);
                visit(*b);
            }
            Instruction::Allocate { stack_need, .. }
            | Instruction::AllocateHeap { stack_need, .. } => {
                for index in 0..*stack_need {
                    visit(Register::Y(index));
                }
            }
            Instruction::InitYregs { regs } => {
                for index in regs {
                    visit(Register::Y(*index));
                }
            }
            Instruction::Send => {
                visit(Register::X(0));
                visit(Register::X(1));
            }
            Instruction::Catch { y, .. }
            | Instruction::Try { y, .. }
            | Instruction::TryEnd { y } => visit(Register::Y(*y)),
            Instruction::CatchEnd { y } | Instruction::TryCase { y } => {
                visit(Register::Y(*y));
                visit(Register::X(0));
            }
            Instruction::RawRaise | Instruction::BuildStacktrace | Instruction::BsInitWritable => {
                visit(Register::X(0))
            }
            Instruction::Call { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::NifStartBifIntercept { .. }
            | Instruction::Apply { .. } => visit(Register::X(0)),
            Instruction::BsMatch { commands, .. } => {
                // Extracted values commit only when the complete command list
                // succeeds. An unconditional mismatch rolls every preceding
                // speculative binding back, and its suffix is unreachable.
                if !commands
                    .iter()
                    .any(|command| matches!(command, BsMatchCommand::NeverMatches))
                {
                    for command in commands {
                        visit_bs_match_defs(command, visit);
                    }
                }
            }
            Instruction::Trim { remaining, .. } => {
                for index in 0..*remaining {
                    visit(Register::Y(index));
                }
            }

            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::CallOnly { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::SelectVal { .. }
            | Instruction::IsTaggedTuple { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::TestHeap { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::RemoveMessage
            | Instruction::Wait { .. }
            | Instruction::Jump { .. }
            | Instruction::CaseEnd { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::WaitTimeout { .. }
            | Instruction::Timeout
            | Instruction::IsNonemptyList { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Raise { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::TestArity { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::Fadd { .. }
            | Instruction::Fsub { .. }
            | Instruction::Fmul { .. }
            | Instruction::Fdiv { .. }
            | Instruction::Fnegate { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. }
            | Instruction::Badmatch { .. }
            | Instruction::IsBitstring { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {}
        }
    }

    /// Visit every float register whose current value this instruction may read.
    pub fn visit_float_register_uses(&self, visit: &mut impl FnMut(FReg)) {
        match self {
            Instruction::FmoveFromFReg { src, .. } | Instruction::Fnegate { src, .. } => {
                visit(*src);
            }
            Instruction::Fadd { a, b, .. }
            | Instruction::Fsub { a, b, .. }
            | Instruction::Fmul { a, b, .. }
            | Instruction::Fdiv { a, b, .. } => {
                visit(*a);
                visit(*b);
            }
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::NifStartBifIntercept { .. }
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Allocate { .. }
            | Instruction::AllocateHeap { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::Call { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::GcBif2 { .. }
            | Instruction::GcBif1 { .. }
            | Instruction::GcBif3 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif1 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::Bif0 { .. }
            | Instruction::SelectVal { .. }
            | Instruction::PutList { .. }
            | Instruction::PutTuple { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::IsTaggedTuple { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::PutRecord { .. }
            | Instruction::Swap { .. }
            | Instruction::TestHeap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Send
            | Instruction::LoopRec { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::RemoveMessage
            | Instruction::Wait { .. }
            | Instruction::Jump { .. }
            | Instruction::CaseEnd { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::GetMapElements { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::PutMapAssoc { .. }
            | Instruction::PutMapExact { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::WaitTimeout { .. }
            | Instruction::Timeout
            | Instruction::IsNonemptyList { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Catch { .. }
            | Instruction::CatchEnd { .. }
            | Instruction::Try { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::Raise { .. }
            | Instruction::MakeFun3(_)
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::TestArity { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsStartMatch4 { .. }
            | Instruction::BsGetTail { .. }
            | Instruction::BsMatch { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsGetInteger2 { .. }
            | Instruction::BsGetFloat2 { .. }
            | Instruction::BsGetBinary2 { .. }
            | Instruction::BsStartMatch3 { .. }
            | Instruction::BsGetPosition { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsCreateBin { .. }
            | Instruction::BsGetUtf8 { .. }
            | Instruction::BsGetUtf16 { .. }
            | Instruction::BsGetUtf32 { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::BsInitWritable
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. }
            | Instruction::Badmatch { .. }
            | Instruction::RawRaise
            | Instruction::BuildStacktrace
            | Instruction::IsBitstring { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {}
        }
    }

    /// Visit every float register whose value this instruction may define.
    pub fn visit_float_register_defs(&self, visit: &mut impl FnMut(FReg)) {
        match self {
            Instruction::Fconv { dst, .. }
            | Instruction::FmoveToFReg { dst, .. }
            | Instruction::Fadd { dst, .. }
            | Instruction::Fsub { dst, .. }
            | Instruction::Fmul { dst, .. }
            | Instruction::Fdiv { dst, .. }
            | Instruction::Fnegate { dst, .. } => visit(*dst),
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::NifStartBifIntercept { .. }
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Allocate { .. }
            | Instruction::AllocateHeap { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::Call { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::GcBif2 { .. }
            | Instruction::GcBif1 { .. }
            | Instruction::GcBif3 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif1 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::Bif0 { .. }
            | Instruction::SelectVal { .. }
            | Instruction::PutList { .. }
            | Instruction::PutTuple { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::IsTaggedTuple { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::PutRecord { .. }
            | Instruction::Swap { .. }
            | Instruction::TestHeap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Send
            | Instruction::LoopRec { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::RemoveMessage
            | Instruction::Wait { .. }
            | Instruction::Jump { .. }
            | Instruction::CaseEnd { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::GetMapElements { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::PutMapAssoc { .. }
            | Instruction::PutMapExact { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::WaitTimeout { .. }
            | Instruction::Timeout
            | Instruction::IsNonemptyList { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Catch { .. }
            | Instruction::CatchEnd { .. }
            | Instruction::Try { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::Raise { .. }
            | Instruction::MakeFun3(_)
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::Apply { .. }
            | Instruction::ApplyLast { .. }
            | Instruction::TestArity { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsStartMatch4 { .. }
            | Instruction::BsGetTail { .. }
            | Instruction::BsMatch { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsGetInteger2 { .. }
            | Instruction::BsGetFloat2 { .. }
            | Instruction::BsGetBinary2 { .. }
            | Instruction::BsStartMatch3 { .. }
            | Instruction::BsGetPosition { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsCreateBin { .. }
            | Instruction::BsGetUtf8 { .. }
            | Instruction::BsGetUtf16 { .. }
            | Instruction::BsGetUtf32 { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::BsInitWritable
            | Instruction::FmoveFromFReg { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. }
            | Instruction::Badmatch { .. }
            | Instruction::RawRaise
            | Instruction::BuildStacktrace
            | Instruction::IsBitstring { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {}
        }
    }

    /// Classify this instruction's normal semantic control flow.
    pub fn flow(&self) -> InstructionFlow {
        match self {
            Instruction::SelectVal { .. } | Instruction::SelectTupleArity { .. } => {
                InstructionFlow::Jump
            }
            Instruction::BsMatch { commands, .. }
                if commands
                    .iter()
                    .any(|command| matches!(command, BsMatchCommand::NeverMatches)) =>
            {
                InstructionFlow::Jump
            }
            Instruction::Jump { .. } | Instruction::LoopRecEnd { .. } => InstructionFlow::Jump,
            Instruction::Call { .. }
            | Instruction::CallExt { .. }
            | Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::Apply { .. } => InstructionFlow::Call,
            Instruction::NifStartBifIntercept { .. }
            | Instruction::CallOnly { .. }
            | Instruction::CallExtOnly { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. }
            | Instruction::ApplyLast { .. } => InstructionFlow::TailCall,
            Instruction::Return => InstructionFlow::Return,
            Instruction::CaseEnd { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Raise { .. }
            | Instruction::Badmatch { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => InstructionFlow::Raise,
            Instruction::Wait { .. } | Instruction::WaitTimeout { .. } => InstructionFlow::Suspend,
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Branch(_),
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Branch(_),
                ..
            } => InstructionFlow::Branch,
            Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
            | Instruction::GcBif2 { .. }
            | Instruction::GcBif1 { .. }
            | Instruction::GcBif3 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif1 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::IsTaggedTuple { .. }
            | Instruction::IsPid { .. }
            | Instruction::IsList { .. }
            | Instruction::IsNil { .. }
            | Instruction::IsAnyNativeRecord { .. }
            | Instruction::IsNativeRecord { .. }
            | Instruction::GetRecordElements { .. }
            | Instruction::IsRecordAccessible { .. }
            | Instruction::GetRecordField { .. }
            | Instruction::PutRecord { .. }
            | Instruction::LoopRec { .. }
            | Instruction::GetMapElements { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::PutMapAssoc { .. }
            | Instruction::PutMapExact { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::IsNonemptyList { .. }
            | Instruction::TestArity { .. }
            | Instruction::BsMatch { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsGetInteger2 { .. }
            | Instruction::BsGetFloat2 { .. }
            | Instruction::BsGetBinary2 { .. }
            | Instruction::BsCreateBin { .. }
            | Instruction::BsGetUtf8 { .. }
            | Instruction::BsGetUtf16 { .. }
            | Instruction::BsGetUtf32 { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::Fadd { .. }
            | Instruction::Fsub { .. }
            | Instruction::Fmul { .. }
            | Instruction::Fdiv { .. }
            | Instruction::IsNeExact { .. }
            | Instruction::IsEq { .. }
            | Instruction::IsNe { .. }
            | Instruction::IsFloat { .. }
            | Instruction::IsNumber { .. }
            | Instruction::IsReference { .. }
            | Instruction::IsPort { .. }
            | Instruction::IsBinary { .. }
            | Instruction::IsFunction { .. }
            | Instruction::IsFunction2 { .. }
            | Instruction::IsBoolean { .. }
            | Instruction::IsBitstring { .. } => InstructionFlow::Branch,
            Instruction::MakeFun3(_)
            | Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Allocate { .. }
            | Instruction::AllocateHeap { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Bif0 { .. }
            | Instruction::PutList { .. }
            | Instruction::PutTuple { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::Swap { .. }
            | Instruction::TestHeap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Send
            | Instruction::RemoveMessage
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::Timeout
            | Instruction::Catch { .. }
            | Instruction::CatchEnd { .. }
            | Instruction::Try { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsStartMatch4 {
                mode: BsStartMode::NoFail | BsStartMode::Resume,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::NoFail | BsStartMode::Resume,
                ..
            }
            | Instruction::BsGetTail { .. }
            | Instruction::BsGetPosition { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsInitWritable
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::FmoveFromFReg { .. }
            | Instruction::Fnegate { .. }
            | Instruction::RawRaise
            | Instruction::BuildStacktrace => InstructionFlow::FallThrough,
        }
    }
}

impl DreamModule {
    /// Return the canonical executable range for `function`.
    ///
    /// The result begins at the function's entry label. It ends before the
    /// next function's complete prologue, including the info label and line
    /// marker that precede `FuncInfo`. Hand-built modules without a `FuncInfo`
    /// prologue fall back to the next entry label. Missing or out-of-bounds
    /// entries return `None`.
    pub fn function_instruction_range(&self, function: &FunctionIr) -> Option<Range<usize>> {
        let start = *self.label_offsets.get(&function.entry)?;
        if start >= self.instructions.len() {
            return None;
        }

        let next_entry = self
            .functions
            .iter()
            .filter_map(|candidate| self.label_offsets.get(&candidate.entry).copied())
            .filter(|candidate| *candidate > start)
            .min()
            .unwrap_or(self.instructions.len());
        let mut end = next_entry.min(self.instructions.len());

        if end < self.instructions.len() {
            let mut cursor = end;
            while cursor > start {
                cursor -= 1;
                if matches!(self.instructions[cursor], Instruction::FuncInfo { .. }) {
                    end = cursor;
                    while end > start
                        && matches!(
                            self.instructions[end - 1],
                            Instruction::Label { .. }
                                | Instruction::Line { .. }
                                | Instruction::DebugLine { .. }
                        )
                    {
                        end -= 1;
                    }
                    break;
                }
            }
        }

        Some(start..end)
    }

    /// Iterate canonical executable ranges in function-definition order.
    ///
    /// The iterator and each range query are allocation-free. A malformed
    /// hand-built function whose entry label is absent is omitted.
    pub fn function_instruction_ranges(
        &self,
    ) -> impl Iterator<Item = FunctionInstructionRange<'_>> + '_ {
        self.functions.iter().filter_map(|function| {
            self.function_instruction_range(function)
                .map(|instructions| FunctionInstructionRange {
                    function,
                    instructions,
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::BifRef;
    use erly_symbols::Atom;

    use super::*;
    use crate::{BsFieldFlags, ExtFunc, Label, PortableModuleAtomImage};

    fn term_uses(instruction: &Instruction) -> Vec<Register> {
        let mut registers = Vec::new();
        instruction.visit_term_register_uses(&mut |register| registers.push(register));
        registers
    }

    fn term_defs(instruction: &Instruction) -> Vec<Register> {
        let mut registers = Vec::new();
        instruction.visit_term_register_defs(&mut |register| registers.push(register));
        registers
    }

    fn float_uses(instruction: &Instruction) -> Vec<FReg> {
        let mut registers = Vec::new();
        instruction.visit_float_register_uses(&mut |register| registers.push(register));
        registers
    }

    fn float_defs(instruction: &Instruction) -> Vec<FReg> {
        let mut registers = Vec::new();
        instruction.visit_float_register_defs(&mut |register| registers.push(register));
        registers
    }

    fn ext(arity: u32) -> ExtFunc {
        let module = "m".parse::<Atom>().expect("test module atom");
        let function = "f".parse::<Atom>().expect("test function atom");
        let image = PortableModuleAtomImage::new(vec![module.clone(), function.clone()])
            .expect("unique test atom image");
        ExtFunc::new(
            image.locus_of(&module).expect("module locus"),
            image.locus_of(&function).expect("function locus"),
            arity,
        )
    }

    #[test]
    fn implicit_call_send_apply_and_runtime_conventions_are_exact() {
        let cases = [
            (
                Instruction::NifStartBifIntercept {
                    bif: BifRef::new(0),
                    arity: 2,
                },
                vec![Register::X(0), Register::X(1)],
                vec![Register::X(0)],
            ),
            (
                Instruction::Call {
                    arity: 2,
                    label: Label(1),
                },
                vec![Register::X(0), Register::X(1)],
                vec![Register::X(0)],
            ),
            (
                Instruction::CallOnly {
                    arity: 2,
                    label: Label(1),
                },
                vec![Register::X(0), Register::X(1)],
                vec![],
            ),
            (
                Instruction::CallExt {
                    arity: 1,
                    dest: ext(1),
                },
                vec![Register::X(0)],
                vec![Register::X(0)],
            ),
            (
                Instruction::CallExtOnly {
                    arity: 1,
                    dest: ext(1),
                },
                vec![Register::X(0)],
                vec![],
            ),
            (
                Instruction::CallFun { arity: 2 },
                vec![Register::X(0), Register::X(1), Register::X(2)],
                vec![Register::X(0)],
            ),
            (
                Instruction::CallFun2 {
                    arity: 2,
                    fun_reg: Register::Y(3),
                },
                vec![Register::X(0), Register::X(1), Register::Y(3)],
                vec![Register::X(0)],
            ),
            (
                Instruction::CallFunLast {
                    arity: 1,
                    dealloc: 2,
                },
                vec![Register::X(0), Register::X(1)],
                vec![],
            ),
            (
                Instruction::Apply { arity: 2 },
                vec![
                    Register::X(0),
                    Register::X(1),
                    Register::X(2),
                    Register::X(3),
                ],
                vec![Register::X(0)],
            ),
            (
                Instruction::ApplyLast {
                    arity: 1,
                    dealloc: 1,
                },
                vec![Register::X(0), Register::X(1), Register::X(2)],
                vec![],
            ),
            (
                Instruction::Send,
                vec![Register::X(0), Register::X(1)],
                vec![Register::X(0), Register::X(1)],
            ),
            (Instruction::Return, vec![Register::X(0)], vec![]),
            (
                Instruction::BsInitWritable,
                vec![Register::X(0)],
                vec![Register::X(0)],
            ),
            (
                Instruction::RawRaise,
                vec![Register::X(0), Register::X(1), Register::X(2)],
                vec![Register::X(0)],
            ),
            (
                Instruction::BuildStacktrace,
                vec![Register::X(0)],
                vec![Register::X(0)],
            ),
        ];

        for (instruction, expected_uses, expected_defs) in cases {
            assert_eq!(term_uses(&instruction), expected_uses, "{instruction:?}");
            assert_eq!(term_defs(&instruction), expected_defs, "{instruction:?}");
        }
    }

    #[test]
    fn nested_operands_and_multi_defs_are_exact_without_gc_liveness() {
        let create = Instruction::BsCreateBin {
            fail: Label::NO_FAIL,
            alloc: 0,
            live: 2,
            unit: 1,
            dst: Register::X(4),
            segments: vec![
                BsConstructSegment::Integer {
                    seg: 0,
                    flags: BsFieldFlags::default(),
                    size: Operand::Register(Register::X(2)),
                    unit: 8,
                    value: Operand::Register(Register::Y(3)),
                },
                BsConstructSegment::Append {
                    seg: 1,
                    value: Operand::Register(Register::X(3)),
                    unit: 8,
                    private: false,
                },
            ],
        };
        assert_eq!(
            term_uses(&create),
            [Register::X(2), Register::Y(3), Register::X(3)]
        );
        assert_eq!(term_defs(&create), [Register::X(4)]);

        let matched = Instruction::BsMatch {
            fail: Label(9),
            ctx: Operand::Register(Register::X(5)),
            commands: vec![
                BsMatchCommand::Integer {
                    live: 2,
                    flags: BsFieldFlags::default(),
                    size: 8,
                    unit: 1,
                    dst: Register::X(6),
                },
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 8,
                    dst: Register::Y(1),
                },
            ],
        };
        assert_eq!(term_uses(&matched), [Register::X(5)]);
        assert_eq!(term_defs(&matched), [Register::X(6), Register::Y(1)]);

        let never_matches = Instruction::BsMatch {
            fail: Label(9),
            ctx: Operand::Register(Register::X(5)),
            commands: vec![
                BsMatchCommand::Integer {
                    live: 2,
                    flags: BsFieldFlags::default(),
                    size: 8,
                    unit: 1,
                    dst: Register::X(6),
                },
                BsMatchCommand::NeverMatches,
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 8,
                    dst: Register::Y(1),
                },
            ],
        };
        assert_eq!(term_uses(&never_matches), [Register::X(5)]);
        assert!(term_defs(&never_matches).is_empty());
        assert_eq!(never_matches.flow(), InstructionFlow::Jump);

        let trimmed = Instruction::Trim {
            words: 2,
            remaining: 3,
        };
        assert_eq!(
            term_uses(&trimmed),
            [Register::Y(2), Register::Y(3), Register::Y(4)]
        );
        assert_eq!(
            term_defs(&trimmed),
            [Register::Y(0), Register::Y(1), Register::Y(2)]
        );
    }

    #[test]
    fn float_register_facts_cover_load_compute_store_and_in_place_defs() {
        let add = Instruction::Fadd {
            fail: Label::NO_FAIL,
            a: FReg(1),
            b: FReg(2),
            dst: FReg(1),
        };
        assert_eq!(float_uses(&add), [FReg(1), FReg(2)]);
        assert_eq!(float_defs(&add), [FReg(1)]);

        let load = Instruction::Fconv {
            src: Operand::Register(Register::Y(0)),
            dst: FReg(3),
        };
        assert_eq!(term_uses(&load), [Register::Y(0)]);
        assert_eq!(float_uses(&load), []);
        assert_eq!(float_defs(&load), [FReg(3)]);

        let store = Instruction::FmoveFromFReg {
            src: FReg(3),
            dst: Register::X(0),
        };
        assert_eq!(float_uses(&store), [FReg(3)]);
        assert_eq!(float_defs(&store), []);
        assert_eq!(term_defs(&store), [Register::X(0)]);
    }

    #[test]
    fn flow_classes_and_targets_cover_every_successor_shape() {
        let cases = [
            (Instruction::Line { index: 0 }, InstructionFlow::FallThrough),
            (
                Instruction::IsInteger {
                    fail: Label(1),
                    src: Operand::Register(Register::X(0)),
                },
                InstructionFlow::Branch,
            ),
            (
                Instruction::SelectVal {
                    src: Operand::Register(Register::X(0)),
                    fail: Label(1),
                    cases: vec![],
                },
                InstructionFlow::Jump,
            ),
            (
                Instruction::Call {
                    arity: 0,
                    label: Label(2),
                },
                InstructionFlow::Call,
            ),
            (
                Instruction::CallOnly {
                    arity: 0,
                    label: Label(2),
                },
                InstructionFlow::TailCall,
            ),
            (Instruction::Return, InstructionFlow::Return),
            (
                Instruction::Badmatch {
                    src: Operand::Register(Register::X(0)),
                },
                InstructionFlow::Raise,
            ),
            (
                Instruction::Wait { start: Label(3) },
                InstructionFlow::Suspend,
            ),
            (
                Instruction::WaitTimeout {
                    start: Label(3),
                    timeout: Operand::Register(Register::X(0)),
                },
                InstructionFlow::Suspend,
            ),
            (
                Instruction::Catch {
                    y: 0,
                    fail: Label(4),
                },
                InstructionFlow::FallThrough,
            ),
        ];
        for (instruction, expected) in cases {
            assert_eq!(instruction.flow(), expected, "{instruction:?}");
        }

        let select = Instruction::SelectVal {
            src: Operand::Register(Register::X(0)),
            fail: Label(1),
            cases: vec![
                (crate::ModuleValue::Nil, Label(2)),
                (crate::ModuleValue::Nil, Label(3)),
            ],
        };
        let mut targets = Vec::new();
        select.visit_label_targets(&mut |target| targets.push(target));
        assert_eq!(targets, [Label(1), Label(2), Label(3)]);

        let no_fail = Instruction::IsInteger {
            fail: Label::NO_FAIL,
            src: Operand::Register(Register::X(0)),
        };
        no_fail.visit_label_targets(&mut |_| panic!("NO_FAIL is not a target"));
    }
}
