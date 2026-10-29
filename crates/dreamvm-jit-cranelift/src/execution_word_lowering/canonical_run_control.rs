//! Source-bound operands for canonical-state native control.
//!
//! These values are compiler inputs, not a runtime operation recipe. The
//! completed-function consumer must independently derive and check every
//! emitted operand and control edge against the same bound source.

use dreamvm_interp::StandardCost;
use dreamvm_ir::{ControlFlowEdgeKind, DreamModule, Instruction, Operand, Register};
use dreamvm_native_statepoint::{TransactionPlan, TransactionPlanRejection};

/// The initial operations whose bounded operands are passed directly to their
/// semantic leaves. Unsupported sources escape before their original body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CanonicalRunOperation {
    Label,
    Line,
    TaggedTuple { source: u32, arity: u32, tag_coordinate: u32 },
    PutTuple { destination: u32, operand_coordinate: u32 },
    Move { source: u32, destination: u32 },
    Swap { left: u32, right: u32 },
    TupleElement { source: u32, index: u32, destination: u32 },
    InitYregs { mask: u64 },
    Allocate { slots: u32, live: u32 },
    AllocateHeap { slots: u32, words: u32, live: u32 },
    GetList { source: u32, head: u32, tail: u32 },
    PutList { head: u32, tail: u32, destination: u32 },
    Deallocate { slots: u32 },
    TestHeap { words: u32, live: u32 },
    TryBegin { y: u32, handler: u32 },
    TryEnd { y: u32 },
    LocalCall { label: u32, arity: u32 },
    ExternalCall { coordinate: u32, arity: u32 },
    FunCall { register: u32, arity: u32 },
    Return,
    BeforeSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CanonicalRunSource {
    pub(crate) ordinal: u32,
    pub(crate) ip: u32,
    pub(crate) debit: u32,
    pub(crate) operation: CanonicalRunOperation,
    pub(crate) successor: Option<u32>,
    pub(crate) failure: Option<u32>,
}

fn register(reg: Register) -> u32 {
    match reg {
        Register::X(index) => u32::from(index),
        Register::Y(index) => (1 << 31) | u32::from(index),
    }
}

fn register_operand(operand: &Operand) -> Option<u32> {
    match operand {
        Operand::Register(reg) => Some(register(*reg)),
        Operand::Literal(_) => None,
    }
}

/// Resolve actual bound instructions once, refusing unrepresentable IPs.
pub(crate) fn canonical_run_sources(
    module: &DreamModule,
    plan: &TransactionPlan,
) -> Result<Vec<CanonicalRunSource>, TransactionPlanRejection> {
    let binding = plan.execution().bind(module).map_err(|_| TransactionPlanRejection::Semantic)?;
    let mut sources = Vec::new();
    sources.try_reserve_exact(plan.sites().len()).map_err(|_| TransactionPlanRejection::Storage)?;
    for (index, site) in plan.sites().iter().enumerate() {
        let ordinal = u32::try_from(index).map_err(|_| TransactionPlanRejection::Storage)?;
        let ip = u32::try_from(site.source.offset.index()).map_err(|_| TransactionPlanRejection::Semantic)?;
        let instruction = binding.resolve_instruction(site.source).ok_or(TransactionPlanRejection::Semantic)?;
        let operation = if site.state.is_some() && site.initialized.is_some() {
            match instruction {
                Instruction::Label { .. } => Some(CanonicalRunOperation::Label),
                Instruction::Line { .. } => Some(CanonicalRunOperation::Line),
                Instruction::IsTaggedTuple { src, arity, .. } => register_operand(src).map(|source| CanonicalRunOperation::TaggedTuple { source, arity: *arity, tag_coordinate: ip }),
                Instruction::PutTuple { dst, .. } => Some(CanonicalRunOperation::PutTuple { destination: register(*dst), operand_coordinate: ip }),
                Instruction::Move { src, dst } => register_operand(src)
                    .map(|source| CanonicalRunOperation::Move { source, destination: register(*dst) }),
                Instruction::Swap { a, b } => Some(CanonicalRunOperation::Swap { left: register(*a), right: register(*b) }),
                Instruction::GetTupleElement { src, index, dst } => register_operand(src)
                    .map(|source| CanonicalRunOperation::TupleElement { source, index: *index, destination: register(*dst) }),
                Instruction::InitYregs { regs } => regs.iter().try_fold(0u64, |mask, &reg| {
                    1u64.checked_shl(u32::from(reg)).map(|bit| mask | bit)
                }).map(|mask| CanonicalRunOperation::InitYregs { mask }),
                Instruction::Allocate { stack_need, live } => Some(CanonicalRunOperation::Allocate { slots: u32::from(*stack_need), live: u32::from(*live) }),
                Instruction::AllocateHeap { stack_need, heap_need, live } => Some(CanonicalRunOperation::AllocateHeap { slots: u32::from(*stack_need), words: *heap_need, live: u32::from(*live) }),
                Instruction::GetList { src, hd, tl } => register_operand(src).map(|source| CanonicalRunOperation::GetList { source, head: register(*hd), tail: register(*tl) }),
                Instruction::PutList { head, tail, dst } => register_operand(head).zip(register_operand(tail)).map(|(head, tail)| CanonicalRunOperation::PutList { head, tail, destination: register(*dst) }),
                Instruction::Deallocate { n } => Some(CanonicalRunOperation::Deallocate { slots: u32::from(*n) }),
                Instruction::TestHeap { heap_need, live } => Some(CanonicalRunOperation::TestHeap { words: *heap_need, live: *live }),
                Instruction::Try { y, fail } => Some(CanonicalRunOperation::TryBegin { y: u32::from(*y), handler: fail.0 }),
                Instruction::TryEnd { y } => Some(CanonicalRunOperation::TryEnd { y: u32::from(*y) }),
                Instruction::Call { arity, label } => Some(CanonicalRunOperation::LocalCall { label: label.0, arity: *arity }),
                Instruction::CallExt { arity, .. } => Some(CanonicalRunOperation::ExternalCall { coordinate: ip, arity: *arity }),
                Instruction::CallFun2 { arity, fun_reg } => Some(CanonicalRunOperation::FunCall { register: register(*fun_reg), arity: *arity }),
                Instruction::Return => Some(CanonicalRunOperation::Return),
                _ => None,
            }
        } else {
            None
        }.unwrap_or(CanonicalRunOperation::BeforeSource);
        let successor = plan.successors(ordinal)
            .find(|edge| matches!(edge.action.kind, ControlFlowEdgeKind::FallThrough | ControlFlowEdgeKind::CallReturn { .. }))
            .and_then(|edge| edge.ordinal);
        let failure = plan.successors(ordinal)
            .find(|edge| matches!(edge.action.kind, ControlFlowEdgeKind::BranchFailure))
            .and_then(|edge| edge.ordinal);
        sources.push(CanonicalRunSource { ordinal, ip, debit: StandardCost::cost(instruction), operation, successor, failure });
    }
    Ok(sources)
}
