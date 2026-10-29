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
    prove_transaction_initialization_with_facts, prove_transaction_return_path,
};

/// Shared work ceiling for all normal-return proofs of one function artifact.
pub const TRANSACTION_RETURN_PATH_WORK_LIMIT: usize =
    crate::integer_recursion_initialization::WORK_LIMIT;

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
    /// CatchEnd only on the proven normal-return path, guarded by the
    /// original caught-exception flag before mutation.
    ConditionalCatchEnd,
    /// Resume canonical bytecode before this source.
    ColdExit,
}

/// Typed canonical operations selected by the source producer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub enum TransactionFrontier {
    /// Original Label marker.
    Label,
    /// Original Line marker.
    Line,
    /// Original DebugLine marker.
    DebugLine,
    /// Original Allocate operation.
    Allocate,
    /// Original AllocateHeap operation.
    AllocateHeap,
    /// Original Deallocate operation.
    Deallocate,
    /// Original Trim operation.
    Trim,
    /// Original TestHeap operation.
    TestHeap,
    /// Original IsAtom operation.
    IsAtom,
    /// Original IsEqExact operation.
    IsEqExact,
    /// Original IsNeExact operation.
    IsNeExact,
    /// Original IsGe operation.
    IsGe,
    /// Original IsLt operation.
    IsLt,
    /// Original IsInteger operation.
    IsInteger,
    /// Original IsNil operation.
    IsNil,
    /// Original IsNonemptyList operation.
    IsNonemptyList,
    /// Original IsPid operation.
    IsPid,
    /// Original IsTaggedTuple operation.
    IsTaggedTuple,
    /// Original IsTuple operation.
    IsTuple,
    /// Original TestArity operation.
    TestArity,
    /// Original GetList operation.
    GetList,
    /// Original GetTl operation.
    GetTl,
    /// Original GetTupleElement operation.
    GetTupleElement,
    /// Original SelectVal operation.
    SelectVal,
    /// Original SelectTupleArity operation.
    SelectTupleArity,
    /// Original PutList operation.
    PutList,
    /// Original PutTuple operation.
    PutTuple,
    /// Original Call operation.
    Call,
    /// Original CallOnly operation.
    CallOnly,
    /// Original CallExt operation.
    CallExt,
    /// Original CallExtOnly operation.
    CallExtOnly,
    /// Original CallFun operation.
    CallFun,
    /// Original CallFun2 operation.
    CallFun2,
    /// Original CallFunLast operation.
    CallFunLast,
    /// Original CallFun2Last operation.
    CallFun2Last,
    /// Original Return operation.
    Return,
    /// Original Bif2 operation after a declined scalar qualification.
    Bif2,
    /// Original GcBif2 operation after a declined scalar qualification.
    GcBif2,
    /// Original Bif0 operation.
    Bif0,
    /// Original Bif1 operation.
    Bif1,
    /// Original GcBif1 operation.
    GcBif1,
    /// Original GcBif3 operation.
    GcBif3,
    /// Original MakeFun3 operation.
    MakeFun3,
    /// Original LiteralMove operation.
    LiteralMove,
    /// Original Send operation.
    Send,
    /// Original LoopRec operation.
    LoopRec,
    /// Original LoopRecEnd operation.
    LoopRecEnd,
    /// Original RemoveMessage operation.
    RemoveMessage,
    /// Original Wait operation.
    Wait,
    /// Original WaitTimeout operation.
    WaitTimeout,
    /// Original Timeout operation.
    Timeout,
    /// Original RecvMarkerReserve operation.
    RecvMarkerReserve,
    /// Original RecvMarkerBind operation.
    RecvMarkerBind,
    /// Original RecvMarkerClear operation.
    RecvMarkerClear,
    /// Original RecvMarkerUse operation.
    RecvMarkerUse,
    /// Original Catch operation.
    Catch,
    /// Original CatchEnd operation.
    CatchEnd,
    /// Original Try operation.
    Try,
    /// Original TryCase operation.
    TryCase,
    /// Original TryEnd operation.
    TryEnd,
    /// Original Badmatch operation.
    Badmatch,
    /// Original CaseEnd operation.
    CaseEnd,
    /// Original BuildStacktrace operation.
    BuildStacktrace,
    /// Original Raise operation.
    Raise,
    /// Original IsReference operation.
    IsReference,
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

/// An immediate or canonical register input to a candidate Small operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TransactionScalarInput {
    /// The original canonical register.
    Register(Register),
    /// An already portable Small literal.
    Small(i64),
}

/// One source-derived scalar operation and its ordered transfer suffix.
///
/// The exact BIF identity and arithmetic operation still require independent
/// binding qualification. This certificate holds no runtime term or receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransactionScalarInterval {
    /// Original arithmetic source ordinal, used for before-source deoptimization.
    source: u32,
    /// Original ordered operands, each read before the result is published.
    inputs: [TransactionScalarInput; 2],
    /// Original destination of the one outstanding arithmetic result.
    destination: Register,
    /// Original successful successor in the same function.
    success: u32,
    /// End of the ordered pure-transfer suffix, exclusive. Equal to success
    /// when that successor is not a uniquely entered transfer.
    transfer_end: u32,
}

impl TransactionScalarInterval {
    /// Exact arithmetic source ordinal.
    pub fn source(self) -> u32 {
        self.source
    }
    /// Original ordered operand pair.
    pub fn inputs(self) -> [TransactionScalarInput; 2] {
        self.inputs
    }
    /// Original destination register.
    pub fn destination(self) -> Register {
        self.destination
    }
    /// Exact successful successor and exclusive ordered-transfer end.
    pub fn successors(self) -> (u32, u32) {
        (self.success, self.transfer_end)
    }
}

/// Initialization proof for one exact canonical returning-call continuation.
///
/// This is compiler-owned. Runtime may use it only for the matching one-shot
/// restored-call offer; it cannot survive a yield, service or exceptional exit.
pub struct TransactionReturnPath {
    plan_fingerprint: [u8; 32],
    call: u32,
    landing: u32,
    states: Vec<Option<InitializedIntegerWords>>,
    fingerprint: [u8; 32],
}

impl TransactionReturnPath {
    /// Original call and the exact successful return landing.
    pub fn endpoints(&self) -> (u32, u32) {
        (self.call, self.landing)
    }

    /// Source kind under this particular normal-return proof. CatchEnd still
    /// requires the live original caught-exception flag to be false.
    pub fn site_kind(
        &self,
        plan: &TransactionPlan,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        ordinal: u32,
    ) -> Option<TransactionSiteKind> {
        if !core::ptr::eq(binding.execution(), &plan.execution)
            || self.plan_fingerprint != plan.fingerprint
        {
            return None;
        }
        let before = self.states.get(ordinal as usize)?.as_ref()?;
        let site = plan.sites.get(ordinal as usize)?;
        let node = plan.execution.instruction(site.source.offset)?;
        if !matches!(node.reachability, InstructionReachability::Reachable(_)) {
            return None;
        }
        let instruction = binding.resolve_node(node)?;
        if matches!(instruction, Instruction::CatchEnd { .. }) {
            return before
                .contains(Register::X(0))
                .then_some(TransactionSiteKind::ConditionalCatchEnd);
        }
        if node
            .term_uses()
            .iter()
            .any(|register| !before.contains(*register))
        {
            return None;
        }
        let kind = classify(instruction);
        (!matches!(kind, TransactionSiteKind::ColdExit)).then_some(kind)
    }

    /// Initialized registers under this exact plan and normal-return proof.
    /// This is static data, not source-entry permission. The runtime must also
    /// use the prequalified source kind and establish the original return
    /// provenance, live geometry and conditional source guard.
    pub fn source_initialization(
        &self,
        plan: &TransactionPlan,
        ordinal: u32,
    ) -> Option<InitializedIntegerWords> {
        if self.plan_fingerprint != plan.fingerprint
            || plan.sites.get(ordinal as usize)?.state.is_none()
        {
            return None;
        }
        self.states.get(ordinal as usize).copied().flatten()
    }

    /// Commitment to this exact origin and path-specific initialization.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// Compiler-owned retained capacity for the conditional proof.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        u64::try_from(
            self.states
                .capacity()
                .checked_mul(core::mem::size_of::<Option<InitializedIntegerWords>>())?,
        )
        .ok()
    }
}

/// One original ordered control action and its local source ordinal, if any.
pub struct TransactionSuccessor<'a> {
    /// Original outcome, transfer and source/target identities.
    pub action: &'a dreamvm_ir::ExecutionAction,
    /// Target ordinal for a whole instruction in this function.
    pub ordinal: Option<u32>,
}

/// Original function semantic IR and its source-ordered transaction sites.
pub struct TransactionPlan {
    execution: CompilerExecutionIr,
    sites: Vec<TransactionSite>,
    entry: u32,
    x_extent: usize,
    y_extent: usize,
    prefix_ends: Vec<u32>,
    predecessors: Vec<u8>,
    fingerprint: [u8; 32],
}

impl TransactionPlan {
    /// Requested retained heap bytes including all source-plan capacities.
    /// Returns `None` on checked geometry overflow.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .capacity()
            .checked_mul(core::mem::size_of::<TransactionSite>())?;
        let prefixes = self
            .prefix_ends
            .capacity()
            .checked_mul(core::mem::size_of::<u32>())?;
        let predecessors = self.predecessors.capacity();
        let local = sites.checked_add(prefixes)?.checked_add(predecessors)?;
        u64::try_from(local).ok()?.checked_add(
            crate::integer_recursion_before_instruction::execution_retained_heap_bytes(
                &self.execution,
            )?,
        )
    }

    /// Source and initialization commitment; execution still requires the
    /// separately joined cost, binding, artifact and runtime authorities.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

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
    /// Iterate the original ordered outcomes without manufacturing control edges.
    pub fn successors(&self, ordinal: u32) -> impl Iterator<Item = TransactionSuccessor<'_>> {
        self.sites
            .get(ordinal as usize)
            .and_then(|site| self.execution.instruction(site.source.offset))
            .into_iter()
            .flat_map(|node| node.actions())
            .map(|action| {
                let ordinal = action.target.and_then(|target| {
                    (target.subsite() == dreamvm_ir::InstructionSubsite::Instruction)
                        .then(|| self.ordinal(target.source()))
                        .flatten()
                });
                TransactionSuccessor { action, ordinal }
            })
    }

    /// Derive the terminal after adjacent same-register tuple projections.
    ///
    /// This is a source query, not permission to execute any field. Every
    /// field still requires its original runtime qualification and accounting.
    pub fn adjacent_tuple_projection_terminal(&self, start: u32) -> Option<u32> {
        // The emitter queries each source. Bound the repeated scan without
        // retaining another span directory or accepting a partial terminal.
        const MAX_PROJECTION_SCAN: u32 = 64;
        self.adjacent_tuple_projection_terminal_bounded(start, MAX_PROJECTION_SCAN)
    }

    fn adjacent_tuple_projection_terminal_bounded(&self, start: u32, limit: u32) -> Option<u32> {
        use dreamvm_ir::ControlFlowEdgeKind;
        let first = self.sites.get(start as usize)?;
        if first.kind != TransactionSiteKind::Frontier(TransactionFrontier::GetTupleElement) {
            return None;
        }
        let first_node = self.execution.instruction(first.source.offset)?;
        let [root] = first_node.term_uses() else {
            return None;
        };
        let mut current = start;
        let mut fields = 0u32;
        loop {
            let site = self.sites.get(current as usize)?;
            let node = self.execution.instruction(site.source.offset)?;
            if site.kind != TransactionSiteKind::Frontier(TransactionFrontier::GetTupleElement)
                || node.term_uses() != [*root]
            {
                return None;
            }
            let [action] = node.actions() else {
                return None;
            };
            if !matches!(action.kind, ControlFlowEdgeKind::FallThrough) {
                return None;
            }
            let next = current.checked_add(1)?;
            let next_site = self.sites.get(next as usize)?;
            if site.source.offset.index().checked_add(1) != Some(next_site.source.offset.index())
                || !action.target.is_some_and(|target| {
                    target.source() == next_site.source
                        && target.subsite() == dreamvm_ir::InstructionSubsite::Instruction
                })
            {
                return None;
            }
            fields += 1;
            let next_node = self.execution.instruction(next_site.source.offset)?;
            if node.term_definitions().contains(root)
                || self.predecessors.get(next as usize) != Some(&1)
                || next_site.kind
                    != TransactionSiteKind::Frontier(TransactionFrontier::GetTupleElement)
                || next_node.term_uses() != [*root]
            {
                return (fields >= 2).then_some(next);
            }
            if fields >= limit {
                return None;
            }
            current = next;
        }
    }

    /// Prove one exact successful returning call within its original function.
    /// Exceptional edges and later calls end this proof rather than inheriting it.
    /// The binding must belong to this exact plan and can be reused for all
    /// call sites during artifact preparation. Share one remaining-work counter
    /// across those calls; it is clamped to the existing preparation ceiling.
    /// Exhaustion leaves zero and refuses before further proof construction.
    ///
    /// # Errors
    /// Returns the original source, initialization, work or storage refusal.
    pub fn normal_return_path(
        &self,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        call: u32,
        work_remaining: &mut usize,
    ) -> Result<TransactionReturnPath, TransactionPlanRejection> {
        if !core::ptr::eq(binding.execution(), &self.execution) {
            return Err(TransactionPlanRejection::Semantic);
        }
        let site = self
            .sites
            .get(call as usize)
            .ok_or(TransactionPlanRejection::Semantic)?;
        if self.source_entry(site.source) != Some(call) {
            return Err(TransactionPlanRejection::Initialization);
        }
        let before = site
            .initialized
            .ok_or(TransactionPlanRejection::Initialization)?;
        *work_remaining = (*work_remaining).min(TRANSACTION_RETURN_PATH_WORK_LIMIT);
        let (landing, states) = prove_transaction_return_path(
            binding,
            call as usize,
            before,
            work_remaining,
            |ordinal| {
                self.execution
                    .instructions()
                    .get(ordinal)
                    .and_then(|node| binding.resolve_node(node))
                    .is_some_and(|instruction| {
                        !matches!(classify(instruction), TransactionSiteKind::ColdExit)
                    })
            },
        )
        .map_err(|error| match error {
            IntegerRecursionInitializationRejection::Semantic => TransactionPlanRejection::Semantic,
            IntegerRecursionInitializationRejection::Storage => TransactionPlanRejection::Storage,
            _ => TransactionPlanRejection::Initialization,
        })?;
        let landing = u32::try_from(landing).map_err(|_| TransactionPlanRejection::Storage)?;
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new();
        digest.update(b"DREAM.transaction.return-path.v1\0");
        digest.update(self.fingerprint);
        digest.update(call.to_le_bytes());
        digest.update(landing.to_le_bytes());
        for state in &states {
            digest.update(u8::from(state.is_some()).to_le_bytes());
            if let Some(words) = state {
                let (x, y) = words.banks();
                for word in x.into_iter().chain(y) {
                    digest.update(word.to_le_bytes());
                }
            }
        }
        Ok(TransactionReturnPath {
            plan_fingerprint: self.fingerprint,
            call,
            landing,
            states,
            fingerprint: digest.finalize().into(),
        })
    }

    /// Return the exact canonical BIF frontier for a scalar candidate that
    /// did not qualify for generated arithmetic.
    pub fn arithmetic_fallback(
        &self,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        ordinal: u32,
    ) -> Option<TransactionFrontier> {
        if !core::ptr::eq(binding.execution(), &self.execution) {
            return None;
        }
        let site = self.sites.get(ordinal as usize)?;
        if site.kind != TransactionSiteKind::ArithmeticCandidate {
            return None;
        }
        let node = self.execution.instruction(site.source.offset)?;
        match binding.resolve_node(node)? {
            Instruction::Bif2 { .. } => Some(TransactionFrontier::Bif2),
            Instruction::GcBif2 { .. } => Some(TransactionFrontier::GcBif2),
            _ => None,
        }
    }

    /// Derive the single-result arithmetic interval from its exact source.
    ///
    /// The caller must independently qualify the actual BIF binding and its
    /// original costs. A failed qualification resumes before the source. The
    /// original successful action retains all clobber and frame transfers;
    /// publication must apply it and the ordered suffix at their source points.
    pub fn scalar_interval(
        &self,
        binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
        ordinal: u32,
    ) -> Option<TransactionScalarInterval> {
        use dreamvm_ir::ControlFlowEdgeKind;
        if !core::ptr::eq(binding.execution(), &self.execution) {
            return None;
        }
        let site = self.sites.get(ordinal as usize)?;
        if site.kind != TransactionSiteKind::ArithmeticCandidate
            || self.source_entry(site.source) != Some(ordinal)
        {
            return None;
        }
        let node = self.execution.instruction(site.source.offset)?;
        let instruction = binding.resolve_node(node)?;
        let (a, b, destination) = match instruction {
            Instruction::Bif2 { a, b, dst, .. } | Instruction::GcBif2 { a, b, dst, .. } => {
                (a, b, *dst)
            }
            _ => return None,
        };
        let input = |operand: &Operand| match operand {
            Operand::Register(register) => Some(TransactionScalarInput::Register(*register)),
            Operand::Literal(value) => match value.as_ref() {
                dreamvm_ir::ModuleValue::Small(value) => {
                    Some(TransactionScalarInput::Small(*value))
                }
                _ => None,
            },
        };
        let mut success = self.successors(ordinal).filter(|edge| {
            matches!(
                edge.action.kind,
                ControlFlowEdgeKind::Resume {
                    kind: dreamvm_ir::ResumeKind::RuntimeCompletion,
                }
            )
        });
        let successor = success.next()?.ordinal?;
        if success.next().is_some() {
            return None;
        }
        let next = usize::try_from(successor).ok()?;
        let transfer_end = if self.predecessors.get(next) == Some(&1) {
            self.prefix_ends
                .get(next)
                .copied()
                .filter(|end| *end > successor)
                .unwrap_or(successor)
        } else {
            successor
        };
        Some(TransactionScalarInterval {
            source: ordinal,
            inputs: [input(a)?, input(b)?],
            destination,
            success: successor,
            transfer_end,
        })
    }

    /// Offer an exact proven source point; refusal keeps canonical bytecode.
    pub fn source_entry(&self, source: InstructionSource) -> Option<u32> {
        let ordinal = self.ordinal(source)?;
        self.entry_kind(ordinal)?;
        Some(ordinal)
    }

    /// Return the proven entry kind for an ordinal already resolved in this plan.
    pub fn entry_kind(&self, ordinal: u32) -> Option<TransactionSiteKind> {
        let site = self.sites.get(ordinal as usize)?;
        (site.state.is_some()
            && site.initialized.is_some()
            && !matches!(site.kind, TransactionSiteKind::ColdExit))
        .then_some(site.kind)
    }

    /// Return a sealed source-ordered transfer prefix starting at this ordinal.
    /// Every included edge is the unique original fallthrough to the next
    /// source and each following source has one incoming CFG action. A join,
    /// branch, handler edge, frontier or cold source ends the prefix.
    pub fn pure_prefix(&self, ordinal: u32) -> Option<&[TransactionSite]> {
        let start = usize::try_from(ordinal).ok()?;
        let end = usize::try_from(*self.prefix_ends.get(start)?).ok()?;
        (end > start).then(|| &self.sites[start..end])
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
    let mut predecessors = Vec::new();
    predecessors
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    predecessors.resize(execution.instructions().len(), 0u8);
    for action in execution.actions() {
        let Some(target) = action.target else {
            continue;
        };
        if target.function() != execution.source
            || target.subsite() != dreamvm_ir::InstructionSubsite::Instruction
        {
            continue;
        }
        let local = target
            .offset()
            .index()
            .checked_sub(start)
            .filter(|local| *local < predecessors.len())
            .ok_or(TransactionPlanRejection::Semantic)?;
        predecessors[local] = predecessors[local].saturating_add(1).min(2);
    }
    let mut x_extent = function.arity as usize;
    let mut y_extent = 0usize;
    for node in execution.instructions() {
        for register in node.term_uses().iter().chain(node.term_definitions()) {
            match register {
                Register::X(index) => x_extent = x_extent.max(usize::from(*index) + 1),
                Register::Y(index) => y_extent = y_extent.max(usize::from(*index) + 1),
            }
        }
        for point in node.statepoints() {
            match &point.roots {
                dreamvm_ir::StatepointRoots::LiveXPrefix(count) => {
                    x_extent = x_extent.max(*count as usize);
                }
                dreamvm_ir::StatepointRoots::Exact(registers) => {
                    for register in registers.iter() {
                        match register {
                            Register::X(index) => x_extent = x_extent.max(usize::from(*index) + 1),
                            Register::Y(index) => y_extent = y_extent.max(usize::from(*index) + 1),
                        }
                    }
                }
                dreamvm_ir::StatepointRoots::BackendDataflow => {}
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
    let mut prefix_ends = Vec::new();
    prefix_ends
        .try_reserve_exact(sites.len())
        .map_err(|_| TransactionPlanRejection::Storage)?;
    prefix_ends.resize(sites.len(), 0u32);
    for start in (0..sites.len()).rev() {
        if sites[start].kind != TransactionSiteKind::PureTransfer {
            continue;
        }
        let next = start + 1;
        if next >= sites.len() {
            continue;
        }
        let node = execution
            .instruction(sites[start].source.offset)
            .ok_or(TransactionPlanRejection::Semantic)?;
        let [action] = node.actions() else {
            continue;
        };
        if !matches!(action.kind, dreamvm_ir::ControlFlowEdgeKind::FallThrough)
            || !action.target.is_some_and(|target| {
                target.source() == sites[next].source
                    && target.subsite() == dreamvm_ir::InstructionSubsite::Instruction
            })
        {
            continue;
        }
        let end = if predecessors[next] == 1 && prefix_ends[next] != 0 {
            prefix_ends[next] as usize
        } else {
            next
        };
        prefix_ends[start] = u32::try_from(end).map_err(|_| TransactionPlanRejection::Storage)?;
    }
    drop(initialization);
    use sha2::{Digest, Sha256};
    let execution_fingerprint =
        crate::canonical_encoding::transaction_execution_fingerprint(&execution)
            .map_err(|_| TransactionPlanRejection::Semantic)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.transaction.plan.v1\0");
    digest.update(execution_fingerprint);
    digest.update(entry.to_le_bytes());
    digest.update((x_extent as u64).to_le_bytes());
    digest.update((y_extent as u64).to_le_bytes());
    for site in &sites {
        digest.update((site.source.offset.index() as u64).to_le_bytes());
        let (tag, frontier) = match site.kind {
            TransactionSiteKind::PureTransfer => (1u16, 0),
            TransactionSiteKind::Control => (2, 0),
            TransactionSiteKind::ArithmeticCandidate => (3, 0),
            TransactionSiteKind::Frontier(value) => (4, value as u16),
            TransactionSiteKind::ColdExit => (5, 0),
            TransactionSiteKind::ConditionalCatchEnd => (6, 0),
        };
        digest.update(tag.to_le_bytes());
        digest.update(frontier.to_le_bytes());
        digest.update(site.source_steps.to_le_bytes());
        digest.update(u8::from(site.initialized.is_some()).to_le_bytes());
        if let Some(words) = site.initialized {
            let (x, y) = words.banks();
            for word in x.into_iter().chain(y) {
                digest.update(word.to_le_bytes());
            }
        }
    }
    let fingerprint = digest.finalize().into();
    Ok(TransactionPlan {
        execution,
        sites,
        entry,
        x_extent,
        y_extent,
        prefix_ends,
        predecessors,
        fingerprint,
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
        Instruction::Jump { .. } => K::Control,
        Instruction::Label { .. } => K::Frontier(F::Label),
        Instruction::Line { .. } => K::Frontier(F::Line),
        Instruction::DebugLine { .. } => K::Frontier(F::DebugLine),
        Instruction::Bif2 { .. } | Instruction::GcBif2 { .. } => K::ArithmeticCandidate,
        Instruction::Allocate { .. } => K::Frontier(F::Allocate),
        Instruction::AllocateHeap { .. } => K::Frontier(F::AllocateHeap),
        Instruction::Deallocate { .. } => K::Frontier(F::Deallocate),
        Instruction::Trim { .. } => K::Frontier(F::Trim),
        Instruction::TestHeap { .. } => K::Frontier(F::TestHeap),
        Instruction::IsAtom { .. } => K::Frontier(F::IsAtom),
        Instruction::IsEqExact { .. } => K::Frontier(F::IsEqExact),
        Instruction::IsNeExact { .. } => K::Frontier(F::IsNeExact),
        Instruction::IsGe { .. } => K::Frontier(F::IsGe),
        Instruction::IsLt { .. } => K::Frontier(F::IsLt),
        Instruction::IsInteger { .. } => K::Frontier(F::IsInteger),
        Instruction::IsNil { .. } => K::Frontier(F::IsNil),
        Instruction::IsNonemptyList { .. } => K::Frontier(F::IsNonemptyList),
        Instruction::IsPid { .. } => K::Frontier(F::IsPid),
        Instruction::IsReference { .. } => K::Frontier(F::IsReference),
        Instruction::IsTaggedTuple { .. } => K::Frontier(F::IsTaggedTuple),
        Instruction::IsTuple { .. } => K::Frontier(F::IsTuple),
        Instruction::TestArity { .. } => K::Frontier(F::TestArity),
        Instruction::GetList { .. } => K::Frontier(F::GetList),
        Instruction::GetTl { .. } => K::Frontier(F::GetTl),
        Instruction::GetTupleElement { .. } => K::Frontier(F::GetTupleElement),
        Instruction::SelectVal { .. } => K::Frontier(F::SelectVal),
        Instruction::SelectTupleArity { .. } => K::Frontier(F::SelectTupleArity),
        Instruction::PutList { .. } => K::Frontier(F::PutList),
        Instruction::PutTuple { .. } => K::Frontier(F::PutTuple),
        Instruction::Call { .. } => K::Frontier(F::Call),
        Instruction::CallOnly { .. } => K::Frontier(F::CallOnly),
        Instruction::CallExt { .. } => K::Frontier(F::CallExt),
        Instruction::CallExtOnly { .. } => K::Frontier(F::CallExtOnly),
        Instruction::CallFun { .. } => K::Frontier(F::CallFun),
        Instruction::CallFun2 { .. } => K::Frontier(F::CallFun2),
        Instruction::CallFunLast { .. } => K::Frontier(F::CallFunLast),
        Instruction::CallFun2Last { .. } => K::Frontier(F::CallFun2Last),
        Instruction::Return => K::Frontier(F::Return),
        Instruction::Bif0 { .. } => K::Frontier(F::Bif0),
        Instruction::Bif1 { .. } => K::Frontier(F::Bif1),
        Instruction::GcBif1 { .. } => K::Frontier(F::GcBif1),
        Instruction::GcBif3 { .. } => K::Frontier(F::GcBif3),
        Instruction::MakeFun3(_) => K::Frontier(F::MakeFun3),
        Instruction::Move { .. } => K::Frontier(F::LiteralMove),
        Instruction::Send => K::Frontier(F::Send),
        Instruction::LoopRec { .. } => K::Frontier(F::LoopRec),
        Instruction::LoopRecEnd { .. } => K::Frontier(F::LoopRecEnd),
        Instruction::RemoveMessage => K::Frontier(F::RemoveMessage),
        Instruction::Wait { .. } => K::Frontier(F::Wait),
        Instruction::WaitTimeout { .. } => K::Frontier(F::WaitTimeout),
        Instruction::Timeout => K::Frontier(F::Timeout),
        Instruction::RecvMarkerReserve { .. } => K::Frontier(F::RecvMarkerReserve),
        Instruction::RecvMarkerBind { .. } => K::Frontier(F::RecvMarkerBind),
        Instruction::RecvMarkerClear { .. } => K::Frontier(F::RecvMarkerClear),
        Instruction::RecvMarkerUse { .. } => K::Frontier(F::RecvMarkerUse),
        Instruction::Catch { .. } => K::Frontier(F::Catch),
        Instruction::CatchEnd { .. } => K::Frontier(F::CatchEnd),
        Instruction::Try { .. } => K::Frontier(F::Try),
        Instruction::TryCase { .. } => K::Frontier(F::TryCase),
        Instruction::TryEnd { .. } => K::Frontier(F::TryEnd),
        Instruction::Badmatch { .. } => K::Frontier(F::Badmatch),
        Instruction::CaseEnd { .. } => K::Frontier(F::CaseEnd),
        Instruction::BuildStacktrace => K::Frontier(F::BuildStacktrace),
        Instruction::Raise { .. } => K::Frontier(F::Raise),
        _ => K::ColdExit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lower_fixture(name: &str) -> DreamModule {
        let _ = dreamvm_bif_erlang::process::selected_process_bif_link_anchor();
        let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
        let mut bifs = dreamvm_bif_erlang::BifTable::new();
        bifs.extend_process_bif_resolver();
        let beam = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("committed BEAM fixture");
        dreamvm_ir::lower(&beam, &bifs).expect("validated fixture lowers")
    }

    fn check_function(
        module: &DreamModule,
        name: &str,
        arity: u32,
        required: &[TransactionFrontier],
        scalar: bool,
    ) {
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == arity && module.atom(function.name).unwrap().as_str() == name
            })
            .expect("fixture contains the actual transaction function");
        let plan = prepare_transaction_plan(module, function)
            .expect("actual function produces a transaction plan");
        let again = prepare_transaction_plan(module, function).unwrap();
        let binding = plan.execution().bind(module).unwrap();
        assert_eq!(plan.fingerprint(), again.fingerprint());
        assert_eq!(plan.sites().len(), plan.execution().instructions().len());
        assert_eq!(
            plan.source_entry(plan.sites()[plan.entry() as usize].source),
            Some(plan.entry())
        );
        assert_eq!(plan.entry_kind(u32::MAX), None);
        for frontier in required {
            assert!(
                plan.sites()
                    .iter()
                    .any(|site| site.kind == TransactionSiteKind::Frontier(*frontier)
                        && plan.source_entry(site.source).is_some()),
                "{name}/{arity} must qualify its original {frontier:?} source"
            );
        }
        if scalar {
            assert!(
                plan.sites().iter().enumerate().any(|(ordinal, site)| {
                    site.kind == TransactionSiteKind::ArithmeticCandidate
                        && plan.scalar_interval(&binding, ordinal as u32).is_some()
                }),
                "{name}/{arity} must admit its original scalar source"
            );
        }
        for (ordinal, site) in plan.sites().iter().enumerate() {
            assert_eq!(plan.ordinal(site.source), Some(ordinal as u32));
            assert_eq!(site.source_steps, 1);
            if let Some(interval) = plan.scalar_interval(&binding, ordinal as u32) {
                assert_eq!(interval.source(), ordinal as u32);
                let (success, end) = interval.successors();
                assert!(success <= end && end as usize <= plan.sites().len());
                assert!(
                    plan.sites()[success as usize..end as usize]
                        .iter()
                        .all(|site| site.kind == TransactionSiteKind::PureTransfer)
                );
                assert!(plan.successors(interval.source()).any(|edge| matches!(
                    edge.action.kind,
                    dreamvm_ir::ControlFlowEdgeKind::Resume {
                        kind: dreamvm_ir::ResumeKind::RuntimeCompletion,
                    }
                ) && edge.ordinal
                    == Some(success)));
            }
            if let Some(prefix) = plan.pure_prefix(ordinal as u32) {
                assert!(!prefix.is_empty());
                assert!(
                    prefix
                        .iter()
                        .all(|source| source.kind == TransactionSiteKind::PureTransfer)
                );
                for pair in prefix.windows(2) {
                    let previous = plan.ordinal(pair[0].source).unwrap();
                    let actions: Vec<_> = plan.successors(previous).collect();
                    assert_eq!(actions.len(), 1);
                    assert!(matches!(
                        actions[0].action.kind,
                        dreamvm_ir::ControlFlowEdgeKind::FallThrough
                    ));
                    assert_eq!(actions[0].ordinal, plan.ordinal(pair[1].source));
                    assert_eq!(
                        plan.execution()
                            .actions()
                            .filter(|action| action
                                .target
                                .is_some_and(|target| target.source() == pair[1].source))
                            .count(),
                        1
                    );
                }
            }
        }
    }

    #[test]
    fn real_callback_source_plan() {
        check_function(
            &lower_fixture("native_gen_server_transaction"),
            "handle_call",
            3,
            &[],
            false,
        );
    }

    #[test]
    fn real_gen_client_source_plan() {
        check_function(
            &lower_fixture("otp/gen"),
            "do_call",
            4,
            &[
                TransactionFrontier::RecvMarkerReserve,
                TransactionFrontier::RecvMarkerBind,
                TransactionFrontier::RecvMarkerUse,
                TransactionFrontier::LoopRec,
                TransactionFrontier::WaitTimeout,
            ],
            false,
        );
    }

    #[test]
    fn real_gen_server_client_handler_source_plan() {
        check_function(
            &lower_fixture("otp/gen_server"),
            "call",
            2,
            &[TransactionFrontier::Catch],
            false,
        );
    }

    #[test]
    fn real_catch_normal_return_proves_x0_without_qualifying_exception_entry() {
        let module = lower_fixture("otp/gen_server");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 2 && module.atom(function.name).unwrap().as_str() == "call"
            })
            .unwrap();
        let plan = prepare_transaction_plan(&module, function).unwrap();
        let binding = plan.execution().bind(&module).unwrap();
        let catch = plan
            .execution()
            .instructions()
            .iter()
            .position(|node| {
                let binding = plan.execution().bind(&module).unwrap();
                matches!(
                    binding.resolve_node(node),
                    Some(Instruction::CatchEnd { .. })
                )
            })
            .unwrap() as u32;
        let mut work_remaining = TRANSACTION_RETURN_PATH_WORK_LIMIT;
        let path = plan
            .sites()
            .iter()
            .enumerate()
            .filter_map(|(ordinal, _)| {
                plan.normal_return_path(&binding, ordinal as u32, &mut work_remaining)
                    .ok()
            })
            .find(|path| {
                path.site_kind(&plan, &binding, catch)
                    == Some(TransactionSiteKind::ConditionalCatchEnd)
            })
            .expect("the actual normal call return proves its CatchEnd");
        assert_eq!(
            plan.source_entry(plan.sites()[catch as usize].source),
            None,
            "merged exceptional entry cannot become an unconditional source"
        );
        assert_eq!(
            path.site_kind(&plan, &binding, catch),
            Some(TransactionSiteKind::ConditionalCatchEnd)
        );
        assert!(
            path.source_initialization(&plan, catch)
                .unwrap()
                .contains(Register::X(0))
        );
        assert_eq!(
            path.site_kind(&plan, &binding, catch + 1),
            Some(TransactionSiteKind::Frontier(TransactionFrontier::IsTuple)),
            "normal X0 remains initialized through CatchEnd"
        );
        assert!(path.retained_heap_bytes().unwrap() > 0);
        let other = prepare_transaction_plan(&module, function).unwrap();
        let other_binding = other.execution().bind(&module).unwrap();
        assert!(
            plan.normal_return_path(&other_binding, path.endpoints().0, &mut work_remaining)
                .is_err(),
            "return proof preparation requires the original plan's binding"
        );
        assert!(
            path.site_kind(&plan, &other_binding, catch).is_none(),
            "a proof cannot use another plan's binding"
        );
        assert!(
            path.site_kind(&plan, &binding, u32::MAX).is_none(),
            "an invalid source cannot use the return proof"
        );
        assert!(path.source_initialization(&plan, u32::MAX).is_none());
        let foreign_module = lower_fixture("g1_counter");
        let foreign_function = foreign_module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3
                    && foreign_module.atom(function.name).unwrap().as_str() == "handle_call"
            })
            .unwrap();
        let foreign_plan = prepare_transaction_plan(&foreign_module, foreign_function).unwrap();
        assert!(path.source_initialization(&foreign_plan, catch).is_none());
        assert_ne!(path.fingerprint(), plan.fingerprint());

        let mut ample = TRANSACTION_RETURN_PATH_WORK_LIMIT;
        plan.normal_return_path(&binding, path.endpoints().0, &mut ample)
            .unwrap();
        let charged = TRANSACTION_RETURN_PATH_WORK_LIMIT - ample;
        assert!(charged > 0);
        let mut shared = charged;
        plan.normal_return_path(&binding, path.endpoints().0, &mut shared)
            .unwrap();
        assert_eq!(shared, 0);
        assert!(matches!(
            plan.normal_return_path(&binding, path.endpoints().0, &mut shared),
            Err(TransactionPlanRejection::Initialization)
        ));
        assert_eq!(shared, 0, "a new proof cannot reset the shared work budget");
    }

    #[test]
    fn real_gen_server_loop_source_plan() {
        check_function(
            &lower_fixture("otp/gen_server"),
            "loop",
            5,
            &[
                TransactionFrontier::LoopRec,
                TransactionFrontier::WaitTimeout,
            ],
            false,
        );
    }

    #[test]
    fn real_gen_server_fun_handler_source_plan() {
        check_function(
            &lower_fixture("otp/gen_server"),
            "try_handle_call",
            4,
            &[
                TransactionFrontier::Try,
                TransactionFrontier::CallFun2,
                TransactionFrontier::TryEnd,
            ],
            false,
        );
    }

    #[test]
    fn real_gen_server_decode_source_plan() {
        check_function(
            &lower_fixture("otp/gen_server"),
            "decode_msg",
            6,
            &[],
            false,
        );
    }

    #[test]
    fn real_gen_server_handle_source_plan() {
        check_function(
            &lower_fixture("otp/gen_server"),
            "handle_msg",
            3,
            &[],
            false,
        );
    }

    #[test]
    fn real_server_adjacent_projection_terminals_follow_original_sources() {
        let module = lower_fixture("otp/gen_server");
        for (name, arity, expected) in [("decode_msg", 6, 3), ("handle_msg", 3, 2)] {
            let function = module
                .functions
                .iter()
                .find(|function| {
                    function.arity == arity && module.atom(function.name).unwrap().as_str() == name
                })
                .unwrap();
            let plan = prepare_transaction_plan(&module, function).unwrap();
            let start = plan
                .sites()
                .iter()
                .enumerate()
                .find_map(|(ordinal, _)| {
                    let end = plan.adjacent_tuple_projection_terminal(ordinal as u32)?;
                    (end - ordinal as u32 == expected).then_some(ordinal as u32)
                })
                .unwrap_or_else(|| {
                    panic!("{name}/{arity} retains its real adjacent {expected}-field projection")
                });
            assert_eq!(
                plan.adjacent_tuple_projection_terminal_bounded(start, expected - 1),
                None,
                "an exhausted scan must refuse rather than invent a partial terminal"
            );
            assert_eq!(
                plan.adjacent_tuple_projection_terminal_bounded(start, expected),
                Some(start + expected)
            );
        }
    }

    #[test]
    fn real_counter_callback_source_plan() {
        check_function(&lower_fixture("g1_counter"), "handle_call", 3, &[], true);
    }
    #[test]
    fn real_ring_scalar_source_plan() {
        check_function(
            &lower_fixture("ring"),
            "loop",
            3,
            &[
                TransactionFrontier::LoopRec,
                TransactionFrontier::RemoveMessage,
                TransactionFrontier::Send,
            ],
            true,
        );
    }
    #[test]
    fn real_gen_reply_reference_source_plan() {
        check_function(
            &lower_fixture("otp/gen"),
            "reply",
            2,
            &[TransactionFrontier::IsReference],
            false,
        );
    }
    #[test]
    fn scalar_candidate_seals_original_aliases_and_declines_wrong_binding() {
        let module = lower_fixture("g1_counter");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3 && module.atom(function.name).unwrap().as_str() == "handle_call"
            })
            .unwrap();
        let plan = prepare_transaction_plan(&module, function).unwrap();
        let other = prepare_transaction_plan(&module, function).unwrap();
        let binding = plan.execution().bind(&module).unwrap();
        let wrong_binding = other.execution().bind(&module).unwrap();
        let interval = plan
            .sites()
            .iter()
            .enumerate()
            .find_map(|(ordinal, _)| plan.scalar_interval(&binding, ordinal as u32))
            .expect("the original callback contains a qualified Small candidate");
        assert_eq!(
            interval.inputs(),
            [
                TransactionScalarInput::Register(Register::X(2)),
                TransactionScalarInput::Small(1)
            ]
        );
        assert_eq!(interval.destination(), Register::X(0));
        assert!(
            plan.scalar_interval(&wrong_binding, interval.source())
                .is_none()
        );
        assert!(plan.scalar_interval(&binding, u32::MAX).is_none());
        assert!(plan.scalar_interval(&binding, plan.entry()).is_none());
        assert_eq!(
            plan.arithmetic_fallback(&binding, interval.source()),
            Some(TransactionFrontier::GcBif2)
        );
        assert!(
            plan.arithmetic_fallback(&wrong_binding, interval.source())
                .is_none()
        );
        let (success, end) = interval.successors();
        assert_eq!(
            success, end,
            "the heap check remains the original next frontier"
        );
        assert_eq!(
            plan.sites()[success as usize].kind,
            TransactionSiteKind::Frontier(TransactionFrontier::TestHeap)
        );
    }

    #[test]
    fn ring_scalar_suffix_keeps_original_order_and_exit_source() {
        let module = lower_fixture("ring");
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3 && module.atom(function.name).unwrap().as_str() == "loop"
            })
            .unwrap();
        let plan = prepare_transaction_plan(&module, function).unwrap();
        let binding = plan.execution().bind(&module).unwrap();
        let interval = plan
            .sites()
            .iter()
            .enumerate()
            .filter_map(|(ordinal, _)| plan.scalar_interval(&binding, ordinal as u32))
            .find(|interval| interval.destination() == Register::X(2))
            .expect("ring keeps the scalar source before its ordered moves");
        assert_eq!(
            interval.inputs(),
            [
                TransactionScalarInput::Register(Register::Y(0)),
                TransactionScalarInput::Small(1)
            ]
        );
        let (success, end) = interval.successors();
        assert_eq!(end - success, 2);
        let moves: Vec<_> = plan.sites()[success as usize..end as usize]
            .iter()
            .map(|site| binding.resolve_instruction(site.source).unwrap())
            .collect();
        assert!(matches!(
            moves[0],
            Instruction::Move {
                src: Operand::Register(Register::Y(1)),
                dst: Register::X(1)
            }
        ));
        assert!(matches!(
            moves[1],
            Instruction::Move {
                src: Operand::Register(Register::Y(2)),
                dst: Register::X(0)
            }
        ));
        let last = plan.successors(end - 1).next().unwrap();
        assert!(matches!(
            last.action.kind,
            dreamvm_ir::ControlFlowEdgeKind::FallThrough
        ));
        assert_eq!(
            last.ordinal,
            Some(end),
            "deoptimization after the prefix returns to the exact original successor"
        );
        assert_eq!(
            plan.sites()[interval.source() as usize].source,
            plan.execution().instructions()[interval.source() as usize].source,
            "overflow or non-Small exits before the original arithmetic source"
        );
    }
}
