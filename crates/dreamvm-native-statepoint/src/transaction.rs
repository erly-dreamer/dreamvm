//! Source-bound planning for complete scoped native transactions.
//!
//! This plan grants no runtime entry, term, code or effect authority. The
//! consumer must join each original source to the canonical instruction cost.

use dreamvm_ir::{
    CompilerExecutionIr, DreamModule, FunctionIr, Instruction, InstructionReachability,
    InstructionSource, InstructionState, Operand, Register,
};

use crate::integer_recursion_initialization::{
    InitializedIntegerWords, IntegerRecursionInitializationRejection,
    prove_transaction_initialization_with_facts,
};

/// The source-bound kind of one transaction instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionSiteKind {
    /// A nonallocating transfer; the consumer must preserve source order.
    PureTransfer,
    /// Source control with no term storage effect.
    Control,
    /// A BIF source whose exact binding must first prove Small arithmetic.
    /// The canonical BIF remains its fallback when that proof fails.
    ArithmeticCandidate,
    /// A canonical typed primitive must execute at this original source.
    Frontier(TransactionFrontier),
    /// Resume canonical bytecode before this source.
    ColdExit,
}

/// Typed canonical operations selected by the source producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionFrontier {
    /// Frame allocation, deallocation, trim or heap check.
    Frame,
    /// Guard, tuple or list observation.
    Read,
    /// Tuple or list construction.
    Build,
    /// Call, fun call, tail transfer or return.
    Call,
    /// BIF operation requiring canonical binding and settlement.
    Bif,
    /// Literal resolution through its original binding owner.
    LiteralMove,
    /// Closure construction through its canonical owner.
    MakeFun,
    /// Message send.
    Send,
    /// Receive cursor, removal, wait or timeout.
    Receive,
    /// Receive marker creation, binding, use or release.
    ReceiveMarker,
    /// Catch or try frame operation.
    Handler,
    /// Canonical exception construction or propagation.
    Exception,
}

/// One original source ordinal and its pre-instruction qualification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionSite {
    /// Exact semantic source in the owned execution IR.
    pub source: InstructionSource,
    /// Structural frame and active handler, when proven.
    pub state: Option<InstructionState>,
    /// Registers initialized on every incoming semantic outcome.
    pub initialized: Option<InitializedIntegerWords>,
    /// Sealed source classification, not an executable permission.
    pub kind: TransactionSiteKind,
    /// This source contributes one original instruction step.
    pub source_steps: u32,
}

/// Original function semantic IR and its source-ordered transaction sites.
pub struct TransactionPlan {
    execution: CompilerExecutionIr,
    sites: Vec<TransactionSite>,
    entry: u32,
    x_extent: usize,
    y_extent: usize,
}

impl TransactionPlan {
    /// Semantic source and ordered control actions retained by this plan.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }
    /// Every original source, including cold and unreachable sources.
    pub fn sites(&self) -> &[TransactionSite] {
        &self.sites
    }
    /// Function entry in the source-ordered directory.
    pub fn entry(&self) -> u32 {
        self.entry
    }
    /// Source-derived logical X and Y extents, not proof-bank capacity.
    pub fn register_extents(&self) -> (usize, usize) {
        (self.x_extent, self.y_extent)
    }
    /// Offer an exact proven source point; refusal keeps canonical bytecode.
    pub fn source_entry(&self, source: InstructionSource) -> Option<u32> {
        let ordinal = self.ordinal(source)?;
        (!matches!(
            self.sites.get(ordinal as usize)?.kind,
            TransactionSiteKind::ColdExit
        ))
        .then_some(ordinal)
    }

    /// Return a sealed source-ordered transfer prefix starting at this ordinal.
    /// Every included edge is the unique original fallthrough to the next
    /// source; a branch, handler edge, frontier or cold source ends it.
    pub fn pure_prefix(&self, ordinal: u32) -> Option<&[TransactionSite]> {
        use dreamvm_ir::{ControlFlowEdgeKind, InstructionSubsite};
        let start = usize::try_from(ordinal).ok()?;
        let first = self.sites.get(start)?;
        if first.kind != TransactionSiteKind::PureTransfer {
            return None;
        }
        let mut end = start + 1;
        while end < self.sites.len() {
            let previous = &self.sites[end - 1];
            let next = &self.sites[end];
            if next.kind != TransactionSiteKind::PureTransfer {
                break;
            }
            let node = self.execution.instruction(previous.source.offset)?;
            let [action] = node.actions() else {
                break;
            };
            if !matches!(action.kind, ControlFlowEdgeKind::FallThrough)
                || action.target.is_none_or(|target| {
                    target.source() != next.source
                        || target.subsite() != InstructionSubsite::Instruction
                })
            {
                break;
            }
            end += 1;
        }
        Some(&self.sites[start..end])
    }

    /// Resolve only an exact source in this function's original directory.
    pub fn ordinal(&self, source: InstructionSource) -> Option<u32> {
        let node = self.execution.instruction(source.offset)?;
        if node.source != source {
            return None;
        }
        let local = source
            .offset
            .index()
            .checked_sub(self.execution.instruction_range().start.index())?;
        u32::try_from(local).ok()
    }
}

/// Source planning refusal before any runtime authority is acquired.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TransactionPlanRejection {
    /// Source binding or semantic facts are inconsistent.
    #[error("transaction source or CFG is inconsistent")]
    Semantic,
    /// Initialization cannot be established within its bounded proof.
    #[error("transaction initialization is unsupported or exceeds its bound")]
    Initialization,
    /// Source plan storage could not be admitted.
    #[error("transaction plan storage admission failed")]
    Storage,
}

/// Build a source-ordered plan from the original compiler execution IR.
///
/// # Errors
/// Returns semantic, initialization or storage refusal before publication.
pub fn prepare_transaction_plan(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<TransactionPlan, TransactionPlanRejection> {
    let facts = module
        .analyze_function(function)
        .map_err(|_| TransactionPlanRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let binding = execution
        .bind(module)
        .map_err(|_| TransactionPlanRejection::Semantic)?;
    let initialization = prove_transaction_initialization_with_facts(
        module, function, &facts, &execution,
    )
    .map_err(|error| match error {
        IntegerRecursionInitializationRejection::Semantic => TransactionPlanRejection::Semantic,
        IntegerRecursionInitializationRejection::Storage => TransactionPlanRejection::Storage,
        _ => TransactionPlanRejection::Initialization,
    })?;
    let start = execution.instruction_range().start.index();
    let entry_ip = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(TransactionPlanRejection::Semantic)?;
    let entry = u32::try_from(
        entry_ip
            .checked_sub(start)
            .ok_or(TransactionPlanRejection::Semantic)?,
    )
    .map_err(|_| TransactionPlanRejection::Storage)?;
    let mut sites = Vec::new();
    sites
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    let mut x_extent = function.arity as usize;
    let mut y_extent = 0usize;
    for node in execution.instructions() {
        for register in node.term_uses().iter().chain(node.term_definitions()) {
            match register {
                Register::X(index) => x_extent = x_extent.max(usize::from(*index) + 1),
                Register::Y(index) => y_extent = y_extent.max(usize::from(*index) + 1),
            }
        }
        let state = match &node.reachability {
            InstructionReachability::Reachable(state) => Some(*state),
            InstructionReachability::Unreachable
            | InstructionReachability::ProofDependent { .. } => None,
        };
        if let Some(InstructionState {
            frame: dreamvm_ir::FrameState::Open { slots },
            ..
        }) = state
        {
            y_extent = y_extent.max(usize::from(slots));
        }
        let initialized = initialization.at(node.source);
        let qualified = state.is_some()
            && initialized.is_some_and(|words| {
                node.term_uses()
                    .iter()
                    .all(|register| words.contains(*register))
            });
        let instruction = binding
            .resolve_node(node)
            .ok_or(TransactionPlanRejection::Semantic)?;
        let kind = if qualified {
            classify(instruction)
        } else {
            TransactionSiteKind::ColdExit
        };
        sites.push(TransactionSite {
            source: node.source,
            state,
            initialized,
            kind,
            source_steps: 1,
        });
    }
    if sites.get(entry as usize).is_none() {
        return Err(TransactionPlanRejection::Semantic);
    }
    drop(binding);
    drop(initialization);
    Ok(TransactionPlan {
        execution,
        sites,
        entry,
        x_extent,
        y_extent,
    })
}

fn classify(instruction: &Instruction) -> TransactionSiteKind {
    use TransactionFrontier as F;
    use TransactionSiteKind as K;
    match instruction {
        Instruction::Move {
            src: Operand::Register(_),
            ..
        }
        | Instruction::Swap { .. }
        | Instruction::InitYregs { .. } => K::PureTransfer,
        Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::DebugLine { .. }
        | Instruction::Jump { .. } => K::Control,
        Instruction::Bif2 { .. } | Instruction::GcBif2 { .. } => K::ArithmeticCandidate,
        Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Deallocate { .. }
        | Instruction::Trim { .. }
        | Instruction::TestHeap { .. } => K::Frontier(F::Frame),
        Instruction::IsAtom { .. }
        | Instruction::IsEqExact { .. }
        | Instruction::IsNeExact { .. }
        | Instruction::IsGe { .. }
        | Instruction::IsLt { .. }
        | Instruction::IsInteger { .. }
        | Instruction::IsNil { .. }
        | Instruction::IsNonemptyList { .. }
        | Instruction::IsPid { .. }
        | Instruction::IsTaggedTuple { .. }
        | Instruction::IsTuple { .. }
        | Instruction::TestArity { .. }
        | Instruction::GetList { .. }
        | Instruction::GetTl { .. }
        | Instruction::GetTupleElement { .. }
        | Instruction::SelectVal { .. }
        | Instruction::SelectTupleArity { .. } => K::Frontier(F::Read),
        Instruction::PutList { .. } | Instruction::PutTuple { .. } => K::Frontier(F::Build),
        Instruction::Call { .. }
        | Instruction::CallOnly { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallExtOnly { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::CallFunLast { .. }
        | Instruction::CallFun2Last { .. }
        | Instruction::Return => K::Frontier(F::Call),
        Instruction::Bif0 { .. }
        | Instruction::Bif1 { .. }
        | Instruction::GcBif1 { .. }
        | Instruction::GcBif3 { .. } => K::Frontier(F::Bif),
        Instruction::MakeFun3(_) => K::Frontier(F::MakeFun),
        Instruction::Move { .. } => K::Frontier(F::LiteralMove),
        Instruction::Send => K::Frontier(F::Send),
        Instruction::LoopRec { .. }
        | Instruction::LoopRecEnd { .. }
        | Instruction::RemoveMessage
        | Instruction::Wait { .. }
        | Instruction::WaitTimeout { .. }
        | Instruction::Timeout => K::Frontier(F::Receive),
        Instruction::RecvMarkerReserve { .. }
        | Instruction::RecvMarkerBind { .. }
        | Instruction::RecvMarkerClear { .. }
        | Instruction::RecvMarkerUse { .. } => K::Frontier(F::ReceiveMarker),
        Instruction::Catch { .. }
        | Instruction::CatchEnd { .. }
        | Instruction::Try { .. }
        | Instruction::TryCase { .. }
        | Instruction::TryEnd { .. } => K::Frontier(F::Handler),
        Instruction::Badmatch { .. }
        | Instruction::CaseEnd { .. }
        | Instruction::BuildStacktrace
        | Instruction::Raise { .. } => K::Frontier(F::Exception),
        _ => K::ColdExit,
    }
}
