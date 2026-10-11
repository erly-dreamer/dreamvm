//! Exact source plans for scoped native term-control regions.
//!
//! The plan owns actual semantic IR and original instruction outcomes. Runtime
//! operation, debit, root and publication evidence must join before activation.

use dreamvm_ir::{
    CompilerExecutionIr, ControlFlowEdgeKind, DreamModule, FunctionIr, Instruction,
    InstructionReachability, InstructionSource, InstructionSubsite, ResumeKind,
};

use crate::integer_recursion_initialization::prove_term_control_initialization;

/// Exact primitive family the scoped runtime must consume without redispatch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermControlOperation {
    /// Canonical register/literal move, with original alias ordering.
    Move,
    /// Original exact equality or inequality guard.
    ExactEqualityGuard,
    /// Original register swap with canonical alias ordering.
    Swap,
    /// Map-family predicate under the original source loan.
    MapTest,
    /// Tuple family, arity or tagged-tuple predicate.
    TupleTest,
    /// One original tuple-field projection.
    TupleProjection,
    /// Dynamic-key lookup retaining the original semantic workspace.
    MapLookup,
    /// Original associative or exact map update.
    MapUpdate,
    /// Original tuple construction through its canonical fitting writer.
    TupleConstruction,
    /// Original heap check, which may require ordinary collection fallback.
    HeapCheck,
    /// Original Return debit, poll and caller continuation.
    Return,
    /// Generic external call through the original Dispatcher.
    CallExt,
    /// Open the source-bound Y-register frame.
    Allocate,
    /// Close the source-bound Y-register frame.
    Deallocate,
    /// Original integer type guard.
    IsInteger,
    /// Original signed greater-than-or-equal guard.
    IsGe,
    /// Original two-argument GC-capable BIF.
    GcBif2,
    /// Source-atomic same-function tail call back to this plan's entry.
    CallOnly,
}

/// Source CFG control, with no runtime term or generation capability.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TermControlFlow {
    /// Seat the actual tail-call source without paying or executing its call.
    BeforeInstructionEscape,
    /// A zero-cost source instruction chooses its exact successor directly.
    Direct(u32),
    /// Scoped operation completion chooses success or its original fail edge.
    Operation {
        /// Exact runtime primitive family.
        operation: TermControlOperation,
        /// Successful source target, absent only for Return. It is a backward
        /// target only for a plan-validated same-function `CallOnly` edge.
        success: Option<u32>,
        /// Conditional failure successor. Absence requires original
        /// before-instruction deopt, including FuncInfo/function-clause edges.
        failure: Option<u32>,
    },
}

/// One original instruction in source order, not a caller-populated receipt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermControlSite {
    /// Exact semantic source consumed by the helper obligation.
    pub source: InstructionSource,
    /// Control derived from that instruction and its authoritative actions.
    pub flow: TermControlFlow,
    /// Opcode reductions, independently joined to the compiler cost model.
    pub opcode_debit: u32,
    /// Fresh epoch qualification occurs before any operation effects.
    pub poll_before_operation: bool,
}

/// Ordered original tuple read operations sharing one scoped source loan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermControlReadSpan {
    /// Original tagged-tuple guard ordinal.
    pub start: u32,
    /// Original fitting heap-check ordinal.
    pub heap: u32,
    /// Original tuple projection ordinal.
    pub projection: u32,
    /// Exact successor after the projection completes.
    pub terminal_success: u32,
    /// Original guard failure edge, absent for before-instruction deopt.
    pub guard_failure: Option<u32>,
}

/// Adjacent branch-free operations that may share one generated entry block.
///
/// The span covers source ordinals in `start..end`. Every member retains its
/// own operation helper and success edge; only the leader's successful edge
/// skips the covered interior entry blocks. `end` is the exact next source
/// ordinal after the span.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TermControlOperationSpan {
    /// Leader ordinal whose success enters the span.
    pub start: u32,
    /// Exclusive end ordinal and exact terminal success target.
    pub end: u32,
}

/// Owned semantic plan for the actual inactive clause-control emitter.
/// No term words, roots, callable lease or publication receipt are retained.
pub struct TermControlPlan {
    execution: CompilerExecutionIr,
    sites: Vec<TermControlSite>,
    entry: u32,
    read_spans: Vec<TermControlReadSpan>,
    operation_spans: Vec<TermControlOperationSpan>,
    fingerprint: [u8; 32],
}

impl TermControlPlan {
    /// Exact semantic IR retained after the compiler context is released.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }
    /// Original reachable sites in source order.
    pub fn sites(&self) -> &[TermControlSite] {
        &self.sites
    }
    /// Requested retained heap payload, including spare plan directory capacity.
    /// Inline packet storage belongs to its containing artifact owner.
    /// Returns `None` on checked geometry overflow.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .capacity()
            .checked_mul(core::mem::size_of::<TermControlSite>())?;
        let spans = self
            .read_spans
            .capacity()
            .checked_mul(core::mem::size_of::<TermControlReadSpan>())?;
        let operation_spans = self
            .operation_spans
            .capacity()
            .checked_mul(core::mem::size_of::<TermControlOperationSpan>())?;
        u64::try_from(sites.checked_add(spans)?.checked_add(operation_spans)?)
            .ok()?
            .checked_add(
                crate::integer_recursion_before_instruction::execution_retained_heap_bytes(
                    &self.execution,
                )?,
            )
    }
    /// Source-bound read span starting at this exact original ordinal.
    pub fn read_span(&self, start: u32) -> Option<&TermControlReadSpan> {
        self.read_spans.iter().find(|span| span.start == start)
    }
    /// Ordered read spans committed by this plan.
    pub fn read_spans(&self) -> &[TermControlReadSpan] {
        &self.read_spans
    }
    /// Source-bound branch-free span beginning at this exact original ordinal.
    pub fn operation_span(&self, start: u32) -> Option<&TermControlOperationSpan> {
        self.operation_spans.iter().find(|span| span.start == start)
    }
    /// Ordered branch-free operation spans committed by this plan.
    pub fn operation_spans(&self) -> &[TermControlOperationSpan] {
        &self.operation_spans
    }
    /// Canonical exact semantic and ordered control commitment.
    /// This digest grants no generation or runtime invocation authority.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }
    /// Entry ordinal in the original reachable-site directory.
    pub fn entry(&self) -> u32 {
        self.entry
    }
}

/// Typed draft refusal, distinct from resource failures eligible for retry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum TermControlRejection {
    /// Original semantic function, outcome or source binding is inconsistent.
    #[error("term-control source or CFG is inconsistent")]
    Semantic,
    /// An actual reachable instruction or active handler is outside this draft.
    #[error("term-control instruction or handler is unsupported")]
    Unsupported,
    /// An operand is not term-initialized on every incoming outcome.
    #[error("term-control operand lacks initialization proof")]
    Initialization,
    /// Bounded control storage cannot be admitted.
    #[error("term-control storage admission failed")]
    Storage,
}

/// Bind source control and produce the plan used by its emitter.
///
/// The bounded loop shape admits at most one Y slot and only a source-atomic
/// same-function tail call to the bound function entry. Other tail calls,
/// handlers, and backward control edges refuse.
///
/// # Errors
/// Returns typed source, unsupported, initialization or storage refusal.
pub fn prepare_term_control_plan(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<TermControlPlan, TermControlRejection> {
    let facts = module
        .analyze_function(function)
        .map_err(|_| TermControlRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let binding = execution
        .bind(module)
        .map_err(|_| TermControlRejection::Semantic)?;
    let initialization =
        prove_term_control_initialization(module, function).map_err(|error| match error {
            crate::IntegerRecursionInitializationRejection::Storage => {
                TermControlRejection::Storage
            }
            crate::IntegerRecursionInitializationRejection::Semantic => {
                TermControlRejection::Semantic
            }
            _ => TermControlRejection::Initialization,
        })?;
    let entry_ip = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(TermControlRejection::Semantic)?;
    let mut sites = Vec::new();
    sites
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| TermControlRejection::Storage)?;
    for node in execution.instructions() {
        let state = match &node.reachability {
            InstructionReachability::Unreachable => continue,
            InstructionReachability::Reachable(state) => state,
            InstructionReachability::ProofDependent { .. } => {
                return Err(TermControlRejection::Unsupported);
            }
        };
        if state.active_handler.is_some()
            || !matches!(
                state.frame,
                dreamvm_ir::FrameState::NoFrame | dreamvm_ir::FrameState::Open { slots: 0 | 1 }
            )
        {
            return Err(TermControlRejection::Unsupported);
        }
        let initialized = initialization
            .at(node.source)
            .ok_or(TermControlRejection::Initialization)?;
        if node
            .term_uses()
            .iter()
            .any(|register| !initialized.contains(*register))
        {
            return Err(TermControlRejection::Initialization);
        }
        let instruction = binding
            .resolve_node(node)
            .ok_or(TermControlRejection::Semantic)?;
        let self_tail_target = match instruction {
            Instruction::CallOnly { arity, label } => {
                let target = module
                    .label_offsets
                    .get(label)
                    .copied()
                    .ok_or(TermControlRejection::Semantic)?;
                if target != entry_ip
                    || *arity != function.arity
                    || state.frame != dreamvm_ir::FrameState::NoFrame
                {
                    None
                } else {
                    let source_ip = node.source.offset.index();
                    let deallocate_ip = source_ip.checked_sub(1);
                    let deallocate = deallocate_ip.and_then(|ip| {
                        module
                            .instructions
                            .get(ip)
                            .map(|instruction| (ip, instruction))
                    });
                    match deallocate {
                        Some((deallocate_ip, Instruction::Deallocate { n }))
                            if *n <= 1
                                && module
                                    .is_source_atomic_tail_call_deallocation(deallocate_ip) =>
                        {
                            let deallocate_facts = facts
                                .instruction(dreamvm_ir::InstructionOffset::new(deallocate_ip))
                                .ok_or(TermControlRejection::Semantic)?;
                            let deallocate_state = deallocate_facts.pre_state();
                            if deallocate_facts.source.function == node.source.function
                                && deallocate_state.is_some_and(|state| {
                                    state.active_handler.is_none()
                                        && state.frame
                                            == (dreamvm_ir::FrameState::Open { slots: *n })
                                })
                            {
                                Some(target)
                            } else {
                                None
                            }
                        }
                        _ => None,
                    }
                }
            }
            _ => None,
        };
        let operation = match instruction {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::FuncInfo { .. }
            | Instruction::Jump { .. } => None,
            Instruction::CallOnly { .. } => {
                self_tail_target.map(|_| TermControlOperation::CallOnly)
            }
            Instruction::CallExt { .. } => Some(TermControlOperation::CallExt),
            Instruction::Allocate { stack_need, .. } if *stack_need <= 1 => {
                if state.frame != dreamvm_ir::FrameState::NoFrame {
                    return Err(TermControlRejection::Unsupported);
                }
                Some(TermControlOperation::Allocate)
            }
            Instruction::Deallocate { n } if *n <= 1 => {
                if state.frame != (dreamvm_ir::FrameState::Open { slots: *n }) {
                    return Err(TermControlRejection::Unsupported);
                }
                Some(TermControlOperation::Deallocate)
            }
            Instruction::IsInteger { .. } => Some(TermControlOperation::IsInteger),
            Instruction::IsGe { .. } => Some(TermControlOperation::IsGe),
            Instruction::GcBif2 { .. } => Some(TermControlOperation::GcBif2),
            Instruction::IsEqExact { .. } | Instruction::IsNeExact { .. } => {
                Some(TermControlOperation::ExactEqualityGuard)
            }
            Instruction::Swap { .. } => Some(TermControlOperation::Swap),
            Instruction::Move { .. } => Some(TermControlOperation::Move),
            Instruction::IsMap { .. } => Some(TermControlOperation::MapTest),
            Instruction::IsTuple { .. }
            | Instruction::TestArity { .. }
            | Instruction::IsTaggedTuple { .. } => Some(TermControlOperation::TupleTest),
            Instruction::GetTupleElement { .. } => Some(TermControlOperation::TupleProjection),
            Instruction::GetMapElements { .. } => Some(TermControlOperation::MapLookup),
            Instruction::PutMapAssoc { .. } | Instruction::PutMapExact { .. } => {
                Some(TermControlOperation::MapUpdate)
            }
            Instruction::PutTuple { .. } => Some(TermControlOperation::TupleConstruction),
            Instruction::TestHeap { .. } => Some(TermControlOperation::HeapCheck),
            Instruction::Return => Some(TermControlOperation::Return),
            _ => return Err(TermControlRejection::Unsupported),
        };
        let mut success = None;
        let mut failure = None;
        for action in node.actions() {
            if matches!(instruction, Instruction::CallOnly { .. }) {
                continue;
            }
            if action.source.subsite() != InstructionSubsite::Instruction {
                return Err(TermControlRejection::Semantic);
            }
            if action.target.is_some_and(|target| {
                target.function() != execution.source
                    || target.subsite() != InstructionSubsite::Instruction
            }) {
                return Err(TermControlRejection::Semantic);
            }
            let target = action.target.map(|target| target.offset().index());
            match &action.kind {
                ControlFlowEdgeKind::FallThrough | ControlFlowEdgeKind::Jump => success = target,
                ControlFlowEdgeKind::CallReturn { .. }
                    if matches!(instruction, Instruction::CallExt { .. }) =>
                {
                    success = target;
                }
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::RuntimeCompletion,
                } if matches!(instruction, Instruction::GcBif2 { .. }) => {
                    success = target;
                }
                ControlFlowEdgeKind::BranchFailure => failure = target,
                ControlFlowEdgeKind::Return
                | ControlFlowEdgeKind::ExceptionEscape
                | ControlFlowEdgeKind::Resume { .. } => {}
                _ => return Err(TermControlRejection::Unsupported),
            }
        }
        // Original source order is the only directory; no numeric runtime selector is minted.
        let target_ordinal = |target: usize,
                              allow_entry_backedge: bool|
         -> Result<u32, TermControlRejection> {
            if target <= node.source.offset.index() && !(allow_entry_backedge && target == entry_ip)
            {
                return Err(TermControlRejection::Unsupported);
            }
            let ordinal = execution
                .instructions()
                .iter()
                .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
                .position(|candidate| candidate.source.offset.index() == target)
                .ok_or(TermControlRejection::Semantic)?;
            u32::try_from(ordinal).map_err(|_| TermControlRejection::Storage)
        };
        let success = match instruction {
            Instruction::CallOnly { .. } => self_tail_target
                .map(|target| target_ordinal(target, true))
                .transpose()?,
            _ => success
                .map(|target| target_ordinal(target, false))
                .transpose()?,
        };
        let failure = match failure {
            Some(target)
                if matches!(
                    module.instructions.get(target),
                    Some(Instruction::FuncInfo { .. })
                ) =>
            {
                None
            }
            target => target
                .map(|target| target_ordinal(target, false))
                .transpose()?,
        };
        let flow =
            if matches!(instruction, Instruction::CallOnly { .. }) && self_tail_target.is_none() {
                TermControlFlow::BeforeInstructionEscape
            } else {
                match operation {
                    None => TermControlFlow::Direct(success.ok_or(TermControlRejection::Semantic)?),
                    Some(operation) => {
                        if success.is_none() && operation != TermControlOperation::Return {
                            return Err(TermControlRejection::Semantic);
                        }
                        TermControlFlow::Operation {
                            operation,
                            success,
                            failure,
                        }
                    }
                }
            };
        sites.push(TermControlSite {
            source: node.source,
            flow,
            opcode_debit: u32::from(matches!(
                operation,
                Some(
                    TermControlOperation::Return
                        | TermControlOperation::CallExt
                        | TermControlOperation::CallOnly
                )
            )),
            poll_before_operation: operation.is_some()
                || matches!(instruction, Instruction::CallOnly { .. }),
        });
    }
    let entry = sites
        .iter()
        .position(|site| site.source.offset.index() == entry_ip)
        .and_then(|entry| u32::try_from(entry).ok())
        .ok_or(TermControlRejection::Semantic)?;
    let mut read_spans = Vec::new();
    read_spans
        .try_reserve_exact(sites.len())
        .map_err(|_| TermControlRejection::Storage)?;
    for (ordinal, site) in sites.iter().enumerate() {
        let TermControlFlow::Operation {
            operation: TermControlOperation::TupleTest,
            success: Some(heap),
            failure: guard_failure,
        } = site.flow
        else {
            continue;
        };
        if heap as usize != ordinal + 1 {
            continue;
        }
        let Some(heap_site) = sites.get(heap as usize) else {
            continue;
        };
        let TermControlFlow::Operation {
            operation: TermControlOperation::HeapCheck,
            success: Some(projection),
            failure: None,
        } = heap_site.flow
        else {
            continue;
        };
        if projection != heap + 1 {
            continue;
        }
        let Some(projection_site) = sites.get(projection as usize) else {
            continue;
        };
        let TermControlFlow::Operation {
            operation: TermControlOperation::TupleProjection,
            success: Some(terminal_success),
            failure: None,
        } = projection_site.flow
        else {
            continue;
        };
        let Some(Instruction::IsTaggedTuple { src, .. }) =
            module.instructions.get(site.source.offset.index())
        else {
            continue;
        };
        let Some(Instruction::GetTupleElement {
            src: projected_src, ..
        }) = module
            .instructions
            .get(projection_site.source.offset.index())
        else {
            continue;
        };
        if src != projected_src {
            continue;
        }
        read_spans.push(TermControlReadSpan {
            start: ordinal as u32,
            heap,
            projection,
            terminal_success,
            guard_failure,
        });
    }
    let mut operation_spans = Vec::new();
    operation_spans
        .try_reserve_exact(sites.len())
        .map_err(|_| TermControlRejection::Storage)?;
    let is_branch_free_operation = |site: &TermControlSite, ordinal: usize| {
        matches!(
            site.flow,
            TermControlFlow::Operation {
                operation:
                    TermControlOperation::Move
                    | TermControlOperation::Allocate
                    | TermControlOperation::Deallocate,
                success: Some(success),
                failure: None,
            } if success as usize == ordinal + 1
        )
    };
    let mut ordinal = 0usize;
    while ordinal < sites.len() {
        if !is_branch_free_operation(&sites[ordinal], ordinal) {
            ordinal += 1;
            continue;
        }
        let start = ordinal;
        let mut end = ordinal + 1;
        while end < sites.len()
            && is_branch_free_operation(&sites[end], end)
            && sites[end - 1].source.function == sites[end].source.function
            && sites[end - 1].source.offset.index().checked_add(1)
                == Some(sites[end].source.offset.index())
        {
            end += 1;
        }
        if end - start >= 2 {
            let start = u32::try_from(start).map_err(|_| TermControlRejection::Storage)?;
            let end = u32::try_from(end).map_err(|_| TermControlRejection::Storage)?;
            operation_spans.push(TermControlOperationSpan { start, end });
        }
        ordinal = end as usize;
    }
    use sha2::{Digest, Sha256};
    let execution_digest =
        crate::integer_recursion_before_instruction::term_control_execution_fingerprint(&execution)
            .map_err(|_| TermControlRejection::Unsupported)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.term-control.plan.v4\0");
    digest.update(execution_digest);
    digest.update(entry.to_le_bytes());
    digest.update((sites.len() as u64).to_le_bytes());
    for site in &sites {
        digest.update((site.source.offset.index() as u64).to_le_bytes());
        digest.update(site.opcode_debit.to_le_bytes());
        digest.update(u32::from(site.poll_before_operation).to_le_bytes());
        match site.flow {
            TermControlFlow::BeforeInstructionEscape => {
                digest.update(12u32.to_le_bytes());
            }
            TermControlFlow::Direct(target) => {
                digest.update(0u32.to_le_bytes());
                digest.update(target.to_le_bytes());
            }
            TermControlFlow::Operation {
                operation,
                success,
                failure,
            } => {
                let tag: u32 = match operation {
                    TermControlOperation::Move => 1,
                    TermControlOperation::MapTest => 2,
                    TermControlOperation::TupleTest => 3,
                    TermControlOperation::TupleProjection => 4,
                    TermControlOperation::MapLookup => 5,
                    TermControlOperation::MapUpdate => 6,
                    TermControlOperation::TupleConstruction => 7,
                    TermControlOperation::HeapCheck => 8,
                    TermControlOperation::Return => 9,
                    TermControlOperation::ExactEqualityGuard => 10,
                    TermControlOperation::Swap => 11,
                    TermControlOperation::CallExt => 13,
                    TermControlOperation::Allocate => 14,
                    TermControlOperation::Deallocate => 15,
                    TermControlOperation::IsInteger => 16,
                    TermControlOperation::IsGe => 17,
                    TermControlOperation::GcBif2 => 18,
                    TermControlOperation::CallOnly => 19,
                };
                digest.update(tag.to_le_bytes());
                for target in [success, failure] {
                    digest.update(u32::from(target.is_some()).to_le_bytes());
                    digest.update(target.unwrap_or(0).to_le_bytes());
                }
            }
        }
    }
    digest.update((read_spans.len() as u64).to_le_bytes());
    for span in &read_spans {
        for ordinal in [
            span.start,
            span.heap,
            span.projection,
            span.terminal_success,
        ] {
            digest.update(ordinal.to_le_bytes());
        }
        digest.update(u32::from(span.guard_failure.is_some()).to_le_bytes());
        digest.update(span.guard_failure.unwrap_or(0).to_le_bytes());
    }
    digest.update((operation_spans.len() as u64).to_le_bytes());
    for span in &operation_spans {
        digest.update(span.start.to_le_bytes());
        digest.update(span.end.to_le_bytes());
    }
    let fingerprint = digest.finalize().into();
    Ok(TermControlPlan {
        execution,
        sites,
        entry,
        read_spans,
        operation_spans,
        fingerprint,
    })
}
