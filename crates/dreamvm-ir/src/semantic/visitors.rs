//! Exhaustive instruction visitors: logical effects, liveness inputs, and register facts.

use crate::{BsMatchCommand, BsStartMode, DreamModule, Instruction, Label, Operand, Register};

use super::types::{
    FrameEffect, HandlerEffect, HandlerKind, HeapEffect, HeapValueKind, InstructionSubsite,
    LivenessInput, MailboxEffect, RaiseEffect, ReceiveMarkerEffect, RuntimeCallKind,
    SemanticEffect, SemanticEffectKind, StatepointReason, StatepointRoots,
};

pub(super) fn whole_instruction_effect(kind: SemanticEffectKind) -> SemanticEffect {
    SemanticEffect {
        subsite: InstructionSubsite::Instruction,
        kind,
    }
}

fn whole_instruction_input(reason: StatepointReason, roots: StatepointRoots) -> LivenessInput {
    LivenessInput {
        subsite: InstructionSubsite::Instruction,
        reason,
        roots,
    }
}

fn visit_raise_for_fail(fail: Label, visit: &mut impl FnMut(SemanticEffect)) {
    if fail == Label::NO_FAIL {
        visit(whole_instruction_effect(SemanticEffectKind::Raise(
            RaiseEffect::May,
        )));
    }
}

impl Instruction {
    /// Visit every orthogonal logical effect of this instruction.
    ///
    /// Effects describe BEAM semantics and remain independent of physical term
    /// storage, root placement, compiler actions, and statepoint layouts.
    pub(crate) fn visit_semantic_effects(
        &self,
        module: &DreamModule,
        visit: &mut impl FnMut(SemanticEffect),
    ) {
        let mut emit = |kind| visit(whole_instruction_effect(kind));
        match self {
            Instruction::Allocate { stack_need, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(0),
                }));
                emit(SemanticEffectKind::Frame(FrameEffect::Open {
                    slots: *stack_need,
                }));
            }
            Instruction::AllocateHeap {
                stack_need,
                heap_need,
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(*heap_need),
                }));
                emit(SemanticEffectKind::Frame(FrameEffect::Open {
                    slots: *stack_need,
                }));
            }
            Instruction::Deallocate { n } => {
                emit(SemanticEffectKind::Frame(FrameEffect::Close { slots: *n }));
            }
            Instruction::Trim { words, remaining } => {
                emit(SemanticEffectKind::Frame(FrameEffect::Trim {
                    words: *words,
                    remaining: *remaining,
                }));
            }
            Instruction::TestHeap { heap_need, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure {
                    words: Some(*heap_need),
                }));
            }
            Instruction::PutList { .. } => emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                HeapValueKind::Cons,
            ))),
            Instruction::PutTuple { .. } | Instruction::UpdateRecord { .. } => emit(
                SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
            ),
            Instruction::MakeFun3(_) => emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                HeapValueKind::Closure,
            ))),
            Instruction::FmoveFromFReg { .. } => emit(SemanticEffectKind::Heap(
                HeapEffect::Consume(HeapValueKind::Float),
            )),
            Instruction::BuildStacktrace => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Stacktrace,
                )));
            }
            Instruction::PutMapAssoc { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Map,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::PutMapExact { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Map,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::PutRecord { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::NativeRecord,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::GcBif1 { fail, .. }
            | Instruction::GcBif2 { fail, .. }
            | Instruction::GcBif3 { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::Bif1 { fail, .. }
            | Instruction::Bif2 { fail, .. }
            | Instruction::Bif3 { fail, .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::Bif0 { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
            }
            Instruction::Call { .. } | Instruction::CallOnly { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Local));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CallExt { .. } | Instruction::CallExtOnly { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::External));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::NifStartBifIntercept { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CallFun { .. }
            | Instruction::CallFun2 { .. }
            | Instruction::CallFunLast { .. }
            | Instruction::CallFun2Last { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Fun));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Apply { .. } | Instruction::ApplyLast { .. } => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Apply));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Send => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Send));
                emit(SemanticEffectKind::SendCommit);
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::LoopRec { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Inspect));
            }
            Instruction::LoopRecEnd { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Advance));
            }
            Instruction::RemoveMessage => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Commit));
            }
            Instruction::Wait { .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
                emit(SemanticEffectKind::Suspend);
            }
            Instruction::WaitTimeout { timeout, .. } => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
                emit(SemanticEffectKind::Suspend);
                if timeout_can_raise(Some(module), timeout) {
                    emit(SemanticEffectKind::Raise(RaiseEffect::May));
                }
            }
            Instruction::Timeout => {
                emit(SemanticEffectKind::Mailbox(MailboxEffect::Reset));
            }
            Instruction::Catch { y, .. } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Install {
                    kind: HandlerKind::Catch,
                    tag: *y,
                }))
            }
            Instruction::Try { y, .. } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Install {
                    kind: HandlerKind::Try,
                    tag: *y,
                }))
            }
            Instruction::CatchEnd { y } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Catch,
                    tag: *y,
                }));
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Stacktrace),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Stacktrace)),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: Some(3) }),
                });
                visit(SemanticEffect {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
                });
            }
            Instruction::TryCase { y } | Instruction::TryEnd { y } => {
                emit(SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Try,
                    tag: *y,
                }))
            }
            Instruction::RecvMarkerReserve { .. } => emit(SemanticEffectKind::ReceiveMarker(
                ReceiveMarkerEffect::Reserve,
            )),
            Instruction::RecvMarkerBind { .. } => {
                emit(SemanticEffectKind::ReceiveMarker(ReceiveMarkerEffect::Bind))
            }
            Instruction::RecvMarkerClear { .. } => emit(SemanticEffectKind::ReceiveMarker(
                ReceiveMarkerEffect::Clear,
            )),
            Instruction::RecvMarkerUse { .. } => {
                emit(SemanticEffectKind::ReceiveMarker(ReceiveMarkerEffect::Use))
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Branch(fail),
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Branch(fail),
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::NoFail,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::NoFail,
                ..
            } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                // The loader does not yet carry OTP's validator proof, so
                // compiler consumers must conservatively retain the
                // malformed-source exception path.
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Resume,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Resume,
                ..
            } => {}
            Instruction::BsGetInteger2 { fail, .. }
            | Instruction::BsGetFloat2 { fail, .. }
            | Instruction::BsGetBinary2 { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsGetTail { .. } | Instruction::BsGetPosition { .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
            }
            Instruction::BsMatch { fail, commands, .. } => {
                for (index, _) in bs_match_live_commands(commands) {
                    visit(SemanticEffect {
                        subsite: InstructionSubsite::BsMatchCommand(index),
                        kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
                    });
                }
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsCreateBin { fail, .. } => {
                emit(SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Binary,
                )));
                visit_raise_for_fail(*fail, visit);
            }
            Instruction::BsSkipBits2 { fail, .. }
            | Instruction::BsTestTail2 { fail, .. }
            | Instruction::BsMatchString { fail, .. }
            | Instruction::BsGetUtf8 { fail, .. }
            | Instruction::BsGetUtf16 { fail, .. }
            | Instruction::BsGetUtf32 { fail, .. }
            | Instruction::BsSkipUtf8 { fail, .. }
            | Instruction::BsSkipUtf16 { fail, .. }
            | Instruction::BsSkipUtf32 { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::BsInitWritable => {
                emit(SemanticEffectKind::RuntimeCall(RuntimeCallKind::Binary));
                emit(SemanticEffectKind::Heap(HeapEffect::Consume(
                    HeapValueKind::Binary,
                )));
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Fconv { .. } => {
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::Fadd { fail, .. }
            | Instruction::Fsub { fail, .. }
            | Instruction::Fmul { fail, .. }
            | Instruction::Fdiv { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::RawRaise => {
                emit(SemanticEffectKind::Raise(RaiseEffect::May));
            }
            Instruction::CaseEnd { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Raise { .. }
            | Instruction::Badmatch { .. }
            | Instruction::TryCaseEnd { .. }
            | Instruction::IfEnd => {
                emit(SemanticEffectKind::Raise(RaiseEffect::Always));
            }
            Instruction::IsEqExact { fail, .. }
            | Instruction::IsGe { fail, .. }
            | Instruction::IsLt { fail, .. }
            | Instruction::IsInteger { fail, .. }
            | Instruction::IsAtom { fail, .. }
            | Instruction::IsTaggedTuple { fail, .. }
            | Instruction::IsPid { fail, .. }
            | Instruction::IsList { fail, .. }
            | Instruction::IsNil { fail, .. }
            | Instruction::IsAnyNativeRecord { fail, .. }
            | Instruction::IsNativeRecord { fail, .. }
            | Instruction::GetRecordElements { fail, .. }
            | Instruction::IsRecordAccessible { fail, .. }
            | Instruction::GetRecordField { fail, .. }
            | Instruction::GetMapElements { fail, .. }
            | Instruction::HasMapFields { fail, .. }
            | Instruction::IsMap { fail, .. }
            | Instruction::IsTuple { fail, .. }
            | Instruction::IsNonemptyList { fail, .. }
            | Instruction::TestArity { fail, .. }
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
            | Instruction::IsBitstring { fail, .. } => visit_raise_for_fail(*fail, visit),
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Return
            | Instruction::SelectVal { .. }
            | Instruction::GetTupleElement { .. }
            | Instruction::Swap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::Jump { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::Fnegate { .. } => {}
        }
    }

    /// Visit every exact GC or statepoint liveness input for this instruction.
    pub(crate) fn visit_liveness_inputs(&self, visit: &mut impl FnMut(LivenessInput)) {
        match self {
            Instruction::Allocate { live, .. } | Instruction::AllocateHeap { live, .. } => {
                visit(whole_instruction_input(
                    StatepointReason::GarbageCollection,
                    StatepointRoots::LiveXPrefix(u32::from(*live)),
                ))
            }
            Instruction::TestHeap { live, .. }
            | Instruction::PutMapAssoc { live, .. }
            | Instruction::PutMapExact { live, .. }
            | Instruction::PutRecord { live, .. }
            | Instruction::BsGetTail { live, .. }
            | Instruction::BsGetInteger2 { live, .. }
            | Instruction::BsGetFloat2 { live, .. }
            | Instruction::BsGetBinary2 { live, .. }
            | Instruction::BsGetPosition { live, .. }
            | Instruction::BsCreateBin { live, .. } => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
                live,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Branch(_) | BsStartMode::NoFail,
                live,
                ..
            } => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsStartMatch4 {
                mode: BsStartMode::Resume,
                ..
            }
            | Instruction::BsStartMatch3 {
                mode: BsStartMode::Resume,
                ..
            } => {}
            Instruction::GcBif1 { live, .. }
            | Instruction::GcBif2 { live, .. }
            | Instruction::GcBif3 { live, .. } => visit(whole_instruction_input(
                StatepointReason::OpaqueRuntime,
                StatepointRoots::LiveXPrefix(*live),
            )),
            Instruction::BsMatch { commands, .. } => {
                for (index, live) in bs_match_live_commands(commands) {
                    visit(LivenessInput {
                        subsite: InstructionSubsite::BsMatchCommand(index),
                        reason: StatepointReason::GarbageCollection,
                        roots: StatepointRoots::LiveXPrefix(live),
                    });
                }
            }
            Instruction::BuildStacktrace => visit(whole_instruction_input(
                StatepointReason::GarbageCollection,
                StatepointRoots::LiveXPrefix(1),
            )),
            Instruction::CatchEnd { .. } => {
                visit(LivenessInput {
                    subsite: InstructionSubsite::CatchEndStacktrace,
                    reason: StatepointReason::OpaqueRuntime,
                    roots: StatepointRoots::Exact(vec![Register::X(1), Register::X(2)]),
                });
                visit(LivenessInput {
                    subsite: InstructionSubsite::CatchEndExitTuple,
                    reason: StatepointReason::GarbageCollection,
                    roots: StatepointRoots::Exact(vec![Register::X(1)]),
                });
            }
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
            | Instruction::NifStartBifIntercept { .. } => {
                visit(whole_instruction_input(
                    StatepointReason::Call,
                    StatepointRoots::BackendDataflow,
                ));
            }
            Instruction::Bif1 { .. }
            | Instruction::Bif2 { .. }
            | Instruction::Bif3 { .. }
            | Instruction::BsInitWritable
            | Instruction::RawRaise => visit(whole_instruction_input(
                StatepointReason::OpaqueRuntime,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::Wait { .. } | Instruction::WaitTimeout { .. } => {
                visit(whole_instruction_input(
                    StatepointReason::Suspension,
                    StatepointRoots::BackendDataflow,
                ))
            }
            Instruction::RemoveMessage | Instruction::Timeout => visit(whole_instruction_input(
                StatepointReason::MailboxCommit,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::Send => visit(whole_instruction_input(
                StatepointReason::SendCommit,
                StatepointRoots::BackendDataflow,
            )),
            Instruction::FuncInfo { .. }
            | Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::NifStart
            | Instruction::OnLoad
            | Instruction::Move { .. }
            | Instruction::Bif0 { .. }
            | Instruction::Deallocate { .. }
            | Instruction::Return
            | Instruction::IsEqExact { .. }
            | Instruction::IsGe { .. }
            | Instruction::IsLt { .. }
            | Instruction::IsInteger { .. }
            | Instruction::IsAtom { .. }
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
            | Instruction::Swap { .. }
            | Instruction::InitYregs { .. }
            | Instruction::LoopRec { .. }
            | Instruction::LoopRecEnd { .. }
            | Instruction::Jump { .. }
            | Instruction::CaseEnd { .. }
            | Instruction::GetHd { .. }
            | Instruction::GetTl { .. }
            | Instruction::GetList { .. }
            | Instruction::GetMapElements { .. }
            | Instruction::HasMapFields { .. }
            | Instruction::IsMap { .. }
            | Instruction::IsTuple { .. }
            | Instruction::SelectTupleArity { .. }
            | Instruction::Trim { .. }
            | Instruction::UpdateRecord { .. }
            | Instruction::IsNonemptyList { .. }
            | Instruction::BadRecord { .. }
            | Instruction::Catch { .. }
            | Instruction::Try { .. }
            | Instruction::TryCase { .. }
            | Instruction::TryEnd { .. }
            | Instruction::Raise { .. }
            | Instruction::MakeFun3(_)
            | Instruction::TestArity { .. }
            | Instruction::RecvMarkerReserve { .. }
            | Instruction::RecvMarkerBind { .. }
            | Instruction::RecvMarkerClear { .. }
            | Instruction::RecvMarkerUse { .. }
            | Instruction::BsSkipBits2 { .. }
            | Instruction::BsTestTail2 { .. }
            | Instruction::BsMatchString { .. }
            | Instruction::BsSetPosition { .. }
            | Instruction::BsGetUtf8 { .. }
            | Instruction::BsGetUtf16 { .. }
            | Instruction::BsGetUtf32 { .. }
            | Instruction::BsSkipUtf8 { .. }
            | Instruction::BsSkipUtf16 { .. }
            | Instruction::BsSkipUtf32 { .. }
            | Instruction::Fconv { .. }
            | Instruction::FmoveToFReg { .. }
            | Instruction::FmoveFromFReg { .. }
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
}

pub(super) fn bs_match_live(command: &BsMatchCommand) -> Option<u32> {
    match command {
        BsMatchCommand::Integer { live, .. }
        | BsMatchCommand::Binary { live, .. }
        | BsMatchCommand::GetTail { live, .. }
        | BsMatchCommand::Utf8 { live, .. }
        | BsMatchCommand::Utf16 { live, .. }
        | BsMatchCommand::Utf32 { live, .. } => Some(*live),
        BsMatchCommand::NeverMatches
        | BsMatchCommand::EnsureAtLeast { .. }
        | BsMatchCommand::EnsureExactly { .. }
        | BsMatchCommand::Eq { .. }
        | BsMatchCommand::Skip { .. } => None,
    }
}

/// `(command index, live)` for each command that has a live count, up to the
/// first `NeverMatches` (later commands are unreachable).
fn bs_match_live_commands(commands: &[BsMatchCommand]) -> impl Iterator<Item = (u32, u32)> + '_ {
    commands
        .iter()
        .enumerate()
        .take_while(|(_, command)| !matches!(command, BsMatchCommand::NeverMatches))
        .map_while(|(index, command)| match u32::try_from(index) {
            Ok(index) => Some((index, command)),
            Err(_) => {
                debug_assert!(false, "bs_match command index exceeds u32");
                None
            }
        })
        .filter_map(|(index, command)| bs_match_live(command).map(|live| (index, live)))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum TimeoutOutcomes {
    Message,
    MessageAndTimeout,
    MessageAndException,
    MessageTimeoutAndException,
}

pub(super) fn timeout_outcomes(module: Option<&DreamModule>, timeout: &Operand) -> TimeoutOutcomes {
    let Operand::Literal(timeout) = timeout else {
        return TimeoutOutcomes::MessageTimeoutAndException;
    };
    match timeout.as_ref() {
        crate::ModuleValue::Atom(atom)
            if module
                .and_then(|module| module.atom(*atom))
                .is_some_and(|atom| atom.as_str() == "infinity") =>
        {
            TimeoutOutcomes::Message
        }
        crate::ModuleValue::Small(value)
            if (0..=crate::MAX_RECEIVE_TIMEOUT_MS as i64).contains(value) =>
        {
            TimeoutOutcomes::MessageAndTimeout
        }
        _ => TimeoutOutcomes::MessageAndException,
    }
}

pub(super) fn timeout_can_raise(module: Option<&DreamModule>, timeout: &Operand) -> bool {
    matches!(
        timeout_outcomes(module, timeout),
        TimeoutOutcomes::MessageAndException | TimeoutOutcomes::MessageTimeoutAndException
    )
}
