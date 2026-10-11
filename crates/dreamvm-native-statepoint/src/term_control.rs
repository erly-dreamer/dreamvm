//! Exact source plans for inactive tuple/map clauses and a bounded counter loop.
//!
//! This is not a reconstruction certificate or an executable product. It owns
//! actual semantic IR and original instruction outcomes; runtime operation,
//! debit and publication evidence must still join before activation.

use dreamvm_ir::{
    CallTarget, CompilerExecutionIr, ControlFlowEdgeKind, DreamModule, FrameEffect, FrameState,
    FunctionIr, HeapEffect, Instruction, InstructionReachability, InstructionSource,
    InstructionSubsite, Label, ModuleValue, Operand, RaiseEffect, Register, ResumeKind,
    RuntimeCallKind, SemanticEffectKind,
};

use crate::integer_recursion_initialization::{
    IntegerRecursionInitializationRejection, prove_integer_recursion_initialization,
    prove_term_control_initialization,
};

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
        /// Successful source successor, absent only for Return.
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

/// Owned semantic plan for the actual inactive clause-control emitter.
/// No term words, roots, callable lease or publication receipt are retained.
pub struct TermControlPlan {
    execution: CompilerExecutionIr,
    sites: Vec<TermControlSite>,
    entry: u32,
    read_spans: Vec<TermControlReadSpan>,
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
        u64::try_from(sites.checked_add(spans)?).ok()?.checked_add(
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

/// Exact source role in the bounded counter-loop plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CounterLoopSiteRole {
    /// Entry guard that separates the zero result from the productive loop.
    EntryGuard,
    /// Literal `ok` result on the zero-count path.
    ZeroResult,
    /// Return on the zero-count path.
    ZeroReturn,
    /// Open the two-slot frame that owns the iteration's Y roots.
    FrameAllocate,
    /// Save X0 (the counter reference) in Y1.
    SaveReference,
    /// Save X1 (the remaining count) in Y0.
    SaveCount,
    /// Load the selected counter index into X1.
    SetCounterIndex,
    /// Load the selected counter delta into X2.
    SetDelta,
    /// Original static CallExt boundary for the selected counter operation.
    CounterCall,
    /// Original no-fail GcBif2 subtraction into X1.
    Decrement,
    /// Restore the reference from Y1 into X0.
    RestoreReference,
    /// Close the two-slot frame before the local tail call.
    FrameDeallocate,
    /// Exact local self-tail CallOnly boundary.
    TailCall,
}

/// Closed source plan for one complete counter-and-tail-call loop.
///
/// The plan owns the exact compiler execution IR and named source sites. It
/// carries no term words, root pointers, BIF registry identity, runtime lease,
/// or executable authority. The JIT must separately match the loaded static
/// BIF table row and actual ABI 3.1 provider before it can emit an admitted
/// artifact.
pub struct CounterLoopPlan {
    execution: CompilerExecutionIr,
    sites: [InstructionSource; 13],
    fingerprint: [u8; 32],
}

impl CounterLoopPlan {
    /// Exact semantic IR retained after compiler preparation ends.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }

    /// Exact source instruction for one source-derived role.
    pub fn site(&self, role: CounterLoopSiteRole) -> InstructionSource {
        self.sites[counter_loop_role_index(role)]
    }

    /// The two ordinary Y roots while the source frame is open.
    pub const fn frame_roots(&self) -> [Register; 2] {
        [Register::Y(0), Register::Y(1)]
    }

    /// Exact open-frame size while the selected CallExt and decrement execute.
    pub const fn frame_slots(&self) -> u16 {
        2
    }

    /// Requested retained heap payload for the exact execution IR.
    ///
    /// The source directory is fixed-size inline data. This counts only the
    /// owned execution IR's requested boxed payload and returns `None` on
    /// checked geometry overflow.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        crate::integer_recursion_before_instruction::execution_retained_heap_bytes(&self.execution)
    }

    /// Canonical counter-loop source and role commitment.
    ///
    /// The fingerprint is not a runtime binding or BIF identity.
    pub fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }
}

/// Why the exact bounded counter-loop shape cannot be qualified.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CounterLoopRejection {
    /// Source identity, action, or target binding is inconsistent.
    #[error("counter-loop source or CFG is inconsistent")]
    Semantic,
    /// A reachable operation or control shape falls outside this plan.
    #[error("counter-loop instruction or control shape is unsupported")]
    Unsupported,
    /// An operand lacks a term-initialization proof.
    #[error("counter-loop operand lacks initialization proof")]
    Initialization,
    /// A bounded proof limit or checked geometry was exceeded.
    #[error("counter-loop source exceeds its proof bound")]
    Bound,
    /// Bounded plan construction could not reserve required storage.
    #[error("counter-loop source-plan storage admission failed")]
    Storage,
}

/// Qualify one complete source-derived counter update and self-tail loop.
///
/// Admission is based on the generic source shape and complete semantic
/// actions. This function deliberately does not inspect a function MFA or
/// resolve a BIF; the owning JIT must match the original CallExt to its exact
/// selected loaded BIF entry before artifact construction.
///
/// # Errors
/// Returns a typed refusal for malformed source, unsupported shape,
/// uninitialized operands, or bounded proof failure.
pub fn prepare_counter_loop_plan(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<CounterLoopPlan, CounterLoopRejection> {
    if function.arity != 2 {
        return Err(CounterLoopRejection::Unsupported);
    }
    let instruction_range = module
        .function_instruction_range(function)
        .ok_or(CounterLoopRejection::Semantic)?;
    if instruction_range.len() > 4096 {
        return Err(CounterLoopRejection::Bound);
    }
    let facts = module
        .analyze_function(function)
        .map_err(|_| CounterLoopRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let binding = execution
        .bind(module)
        .map_err(|_| CounterLoopRejection::Semantic)?;
    if !execution.unresolved_outcomes().is_empty() {
        return Err(CounterLoopRejection::Unsupported);
    }

    let initialization =
        prove_integer_recursion_initialization(module, function).map_err(|error| match error {
            IntegerRecursionInitializationRejection::Semantic => CounterLoopRejection::Semantic,
            IntegerRecursionInitializationRejection::Storage => CounterLoopRejection::Storage,
            IntegerRecursionInitializationRejection::ProofLimit => CounterLoopRejection::Bound,
            IntegerRecursionInitializationRejection::UnsupportedInitialization => {
                CounterLoopRejection::Unsupported
            }
        })?;

    let entry_offset = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(CounterLoopRejection::Semantic)?;
    let entry_guard = next_counter_instruction(&execution, module, entry_offset)
        .ok_or(CounterLoopRejection::Semantic)?;
    let guard_node = counter_node(&execution, entry_guard)?;
    require_frame(guard_node, FrameState::NoFrame)?;
    require_effects(guard_node, &[])?;

    let (zero_target, loop_target) = match binding
        .resolve_node(guard_node)
        .ok_or(CounterLoopRejection::Semantic)?
    {
        Instruction::IsEqExact { fail, a, b } => {
            if !counter_zero_test(a, b) {
                return Err(CounterLoopRejection::Unsupported);
            }
            let zero = unique_action_target(guard_node, |kind| {
                matches!(kind, ControlFlowEdgeKind::FallThrough)
            })?;
            let body = unique_action_target(guard_node, |kind| {
                matches!(kind, ControlFlowEdgeKind::BranchFailure)
            })?;
            if normalized_counter_target(&execution, module, body)
                != module
                    .label_offsets
                    .get(fail)
                    .copied()
                    .and_then(|offset| next_counter_instruction(&execution, module, offset))
            {
                return Err(CounterLoopRejection::Semantic);
            }
            (zero, body)
        }
        Instruction::SelectVal { src, fail, cases } => {
            if src != &Operand::Register(Register::X(1))
                || cases.len() != 1
                || cases[0].0 != ModuleValue::Small(0)
            {
                return Err(CounterLoopRejection::Unsupported);
            }
            let zero = unique_action_target(guard_node, |kind| {
                matches!(kind, ControlFlowEdgeKind::SelectCase { index: 0 })
            })?;
            let body = unique_action_target(guard_node, |kind| {
                matches!(kind, ControlFlowEdgeKind::SelectDefault)
            })?;
            if normalized_counter_target(&execution, module, zero)
                != module
                    .label_offsets
                    .get(&cases[0].1)
                    .copied()
                    .and_then(|offset| next_counter_instruction(&execution, module, offset))
                || normalized_counter_target(&execution, module, body)
                    != module
                        .label_offsets
                        .get(fail)
                        .copied()
                        .and_then(|offset| next_counter_instruction(&execution, module, offset))
            {
                return Err(CounterLoopRejection::Semantic);
            }
            (zero, body)
        }
        _ => return Err(CounterLoopRejection::Unsupported),
    };
    if guard_node.actions().len() != 2 {
        return Err(CounterLoopRejection::Unsupported);
    }
    let zero_start = normalized_counter_target(&execution, module, zero_target)
        .ok_or(CounterLoopRejection::Semantic)?;
    let loop_start = normalized_counter_target(&execution, module, loop_target)
        .ok_or(CounterLoopRejection::Semantic)?;

    let zero_result = zero_start;
    let zero_result_node = counter_node(&execution, zero_result)?;
    require_frame(zero_result_node, FrameState::NoFrame)?;
    require_effects(zero_result_node, &[])?;
    match binding
        .resolve_node(zero_result_node)
        .ok_or(CounterLoopRejection::Semantic)?
    {
        Instruction::Move {
            src: Operand::Literal(value),
            dst: Register::X(0),
        } if matches!(value.as_ref(), ModuleValue::Atom(atom) if module.atom(*atom).is_some_and(|name| name.as_str() == "ok")) =>
            {}
        _ => return Err(CounterLoopRejection::Unsupported),
    }
    let zero_return = next_counter_instruction(&execution, module, zero_result + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let zero_return_node = counter_node(&execution, zero_return)?;
    require_frame(zero_return_node, FrameState::NoFrame)?;
    require_effects(zero_return_node, &[])?;
    if !matches!(
        binding
            .resolve_node(zero_return_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::Return
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    require_return_action(zero_return_node)?;
    require_fallthrough_to(&execution, module, zero_result_node, zero_return)?;

    let frame_allocate = loop_start;
    let allocate_node = counter_node(&execution, frame_allocate)?;
    require_frame(allocate_node, FrameState::NoFrame)?;
    require_effects(
        allocate_node,
        &[
            SemanticEffectKind::Heap(HeapEffect::Ensure { words: Some(0) }),
            SemanticEffectKind::Frame(FrameEffect::Open { slots: 2 }),
        ],
    )?;
    if !matches!(
        binding
            .resolve_node(allocate_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::Allocate { stack_need: 2, .. }
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    let save_count = next_counter_instruction(&execution, module, frame_allocate + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let save_count_node = counter_node(&execution, save_count)?;
    require_frame(save_count_node, FrameState::Open { slots: 2 })?;
    require_effects(save_count_node, &[])?;
    require_move(
        binding
            .resolve_node(save_count_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Operand::Register(Register::X(1)),
        Register::Y(0),
    )?;
    let save_reference = next_counter_instruction(&execution, module, save_count + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let save_reference_node = counter_node(&execution, save_reference)?;
    require_frame(save_reference_node, FrameState::Open { slots: 2 })?;
    require_effects(save_reference_node, &[])?;
    require_move(
        binding
            .resolve_node(save_reference_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Operand::Register(Register::X(0)),
        Register::Y(1),
    )?;
    let set_counter_index = next_counter_instruction(&execution, module, save_reference + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let set_counter_index_node = counter_node(&execution, set_counter_index)?;
    require_frame(set_counter_index_node, FrameState::Open { slots: 2 })?;
    require_effects(set_counter_index_node, &[])?;
    require_move(
        binding
            .resolve_node(set_counter_index_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Operand::Literal(Box::new(ModuleValue::Small(1))),
        Register::X(1),
    )?;
    let set_delta = next_counter_instruction(&execution, module, set_counter_index + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let set_delta_node = counter_node(&execution, set_delta)?;
    require_frame(set_delta_node, FrameState::Open { slots: 2 })?;
    require_effects(set_delta_node, &[])?;
    require_move(
        binding
            .resolve_node(set_delta_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Operand::Literal(Box::new(ModuleValue::Small(1))),
        Register::X(2),
    )?;
    let counter_call = next_counter_instruction(&execution, module, set_delta + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let counter_call_node = counter_node(&execution, counter_call)?;
    require_frame(counter_call_node, FrameState::Open { slots: 2 })?;
    require_effects(
        counter_call_node,
        &[
            SemanticEffectKind::RuntimeCall(RuntimeCallKind::External),
            SemanticEffectKind::Raise(RaiseEffect::May),
        ],
    )?;
    if !matches!(
        binding
            .resolve_node(counter_call_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::CallExt { arity: 3, dest } if dest.arity == 3
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    let decrement = next_counter_instruction(&execution, module, counter_call + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    require_external_call_actions(&execution, module, counter_call_node, decrement)?;
    let decrement_node = counter_node(&execution, decrement)?;
    require_frame(decrement_node, FrameState::Open { slots: 2 })?;
    require_effects(
        decrement_node,
        &[
            SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
            SemanticEffectKind::RuntimeCall(RuntimeCallKind::Bif),
            SemanticEffectKind::Raise(RaiseEffect::May),
        ],
    )?;
    if !matches!(
        binding
            .resolve_node(decrement_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::GcBif2 {
            fail: Label::NO_FAIL,
            a: Operand::Register(Register::Y(0)),
            b: Operand::Literal(value),
            dst: Register::X(1),
            ..
        } if matches!(value.as_ref(), ModuleValue::Small(1))
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    let restore_reference = next_counter_instruction(&execution, module, decrement + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    require_arithmetic_actions(&execution, module, decrement_node, restore_reference)?;
    let restore_reference_node = counter_node(&execution, restore_reference)?;
    require_frame(restore_reference_node, FrameState::Open { slots: 2 })?;
    require_effects(restore_reference_node, &[])?;
    require_move(
        binding
            .resolve_node(restore_reference_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Operand::Register(Register::Y(1)),
        Register::X(0),
    )?;
    let frame_deallocate = next_counter_instruction(&execution, module, restore_reference + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let deallocate_node = counter_node(&execution, frame_deallocate)?;
    require_frame(deallocate_node, FrameState::Open { slots: 2 })?;
    require_effects(
        deallocate_node,
        &[SemanticEffectKind::Frame(FrameEffect::Close { slots: 2 })],
    )?;
    if !matches!(
        binding
            .resolve_node(deallocate_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::Deallocate { n: 2 }
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    let tail_call = next_counter_instruction(&execution, module, frame_deallocate + 1)
        .ok_or(CounterLoopRejection::Semantic)?;
    let tail_call_node = counter_node(&execution, tail_call)?;
    require_frame(tail_call_node, FrameState::NoFrame)?;
    require_effects(
        tail_call_node,
        &[
            SemanticEffectKind::RuntimeCall(RuntimeCallKind::Local),
            SemanticEffectKind::Raise(RaiseEffect::May),
        ],
    )?;
    if !matches!(
        binding
            .resolve_node(tail_call_node)
            .ok_or(CounterLoopRejection::Semantic)?,
        Instruction::CallOnly { arity: 2, label } if *label == function.entry
    ) {
        return Err(CounterLoopRejection::Unsupported);
    }
    require_self_tail_action(tail_call_node, function.entry)?;

    for statepoint in [counter_call_node, decrement_node] {
        let initialized = initialization
            .at(statepoint.source)
            .ok_or(CounterLoopRejection::Initialization)?;
        if ![Register::Y(0), Register::Y(1)]
            .into_iter()
            .all(|root| initialized.contains(root))
        {
            return Err(CounterLoopRejection::Initialization);
        }
    }

    require_fallthrough_to(&execution, module, allocate_node, save_count)?;
    require_fallthrough_to(&execution, module, save_count_node, save_reference)?;
    require_fallthrough_to(&execution, module, save_reference_node, set_counter_index)?;
    require_fallthrough_to(&execution, module, set_counter_index_node, set_delta)?;
    require_fallthrough_to(&execution, module, set_delta_node, counter_call)?;
    require_fallthrough_to(&execution, module, restore_reference_node, frame_deallocate)?;
    require_fallthrough_to(&execution, module, deallocate_node, tail_call)?;

    let role_sources = [
        entry_guard,
        zero_result,
        zero_return,
        frame_allocate,
        save_reference,
        save_count,
        set_counter_index,
        set_delta,
        counter_call,
        decrement,
        restore_reference,
        frame_deallocate,
        tail_call,
    ];
    for node in execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable())
    {
        let offset = node.source.offset.index();
        if role_sources.contains(&offset) {
            if !node.term_uses().iter().all(|register| {
                initialization
                    .at(node.source)
                    .is_some_and(|state| state.contains(*register))
            }) {
                return Err(CounterLoopRejection::Initialization);
            }
            continue;
        }
        let instruction = binding
            .resolve_node(node)
            .ok_or(CounterLoopRejection::Semantic)?;
        if !counter_loop_marker(instruction)
            || !node.effects().is_empty()
            || !node.term_uses().is_empty()
            || !node.term_definitions().is_empty()
            || !node.statepoints().is_empty()
            || !node.internal_subsites().is_empty()
        {
            return Err(CounterLoopRejection::Unsupported);
        }
        let next = next_counter_instruction(&execution, module, offset + 1)
            .ok_or(CounterLoopRejection::Semantic)?;
        require_fallthrough_to(&execution, module, node, next)?;
    }

    use sha2::{Digest, Sha256};
    let execution_digest =
        crate::integer_recursion_before_instruction::term_control_execution_fingerprint(&execution)
            .map_err(|_| CounterLoopRejection::Unsupported)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.term-control.counter-loop.plan.v1\0");
    digest.update(execution_digest);
    for (role, source) in [
        (CounterLoopSiteRole::EntryGuard, entry_guard),
        (CounterLoopSiteRole::ZeroResult, zero_result),
        (CounterLoopSiteRole::ZeroReturn, zero_return),
        (CounterLoopSiteRole::FrameAllocate, frame_allocate),
        (CounterLoopSiteRole::SaveReference, save_reference),
        (CounterLoopSiteRole::SaveCount, save_count),
        (CounterLoopSiteRole::SetCounterIndex, set_counter_index),
        (CounterLoopSiteRole::SetDelta, set_delta),
        (CounterLoopSiteRole::CounterCall, counter_call),
        (CounterLoopSiteRole::Decrement, decrement),
        (CounterLoopSiteRole::RestoreReference, restore_reference),
        (CounterLoopSiteRole::FrameDeallocate, frame_deallocate),
        (CounterLoopSiteRole::TailCall, tail_call),
    ] {
        digest.update((counter_loop_role_index(role) as u32).to_le_bytes());
        digest.update(
            u64::try_from(source)
                .map_err(|_| CounterLoopRejection::Bound)?
                .to_le_bytes(),
        );
    }
    digest.update(2u16.to_le_bytes());
    for register in [Register::Y(0), Register::Y(1)] {
        match register {
            Register::X(index) => {
                digest.update([0]);
                digest.update(index.to_le_bytes());
            }
            Register::Y(index) => {
                digest.update([1]);
                digest.update(index.to_le_bytes());
            }
        }
    }
    let sites = role_sources.map(|offset| {
        execution
            .instructions()
            .iter()
            .find(|node| node.source.offset.index() == offset)
            .expect("qualified source role belongs to the owned execution IR")
            .source
    });
    Ok(CounterLoopPlan {
        execution,
        sites,
        fingerprint: digest.finalize().into(),
    })
}

const fn counter_loop_role_index(role: CounterLoopSiteRole) -> usize {
    match role {
        CounterLoopSiteRole::EntryGuard => 0,
        CounterLoopSiteRole::ZeroResult => 1,
        CounterLoopSiteRole::ZeroReturn => 2,
        CounterLoopSiteRole::FrameAllocate => 3,
        CounterLoopSiteRole::SaveReference => 4,
        CounterLoopSiteRole::SaveCount => 5,
        CounterLoopSiteRole::SetCounterIndex => 6,
        CounterLoopSiteRole::SetDelta => 7,
        CounterLoopSiteRole::CounterCall => 8,
        CounterLoopSiteRole::Decrement => 9,
        CounterLoopSiteRole::RestoreReference => 10,
        CounterLoopSiteRole::FrameDeallocate => 11,
        CounterLoopSiteRole::TailCall => 12,
    }
}

fn next_counter_instruction(
    execution: &CompilerExecutionIr,
    module: &DreamModule,
    from: usize,
) -> Option<usize> {
    execution
        .instructions()
        .iter()
        .filter(|node| node.is_reachable() && node.source.offset.index() >= from)
        .find_map(|node| {
            let instruction = module.instructions.get(node.source.offset.index())?;
            (!counter_loop_marker(instruction)).then_some(node.source.offset.index())
        })
}

fn normalized_counter_target(
    execution: &CompilerExecutionIr,
    module: &DreamModule,
    target: Option<usize>,
) -> Option<usize> {
    next_counter_instruction(execution, module, target?)
}

fn counter_node(
    execution: &CompilerExecutionIr,
    offset: usize,
) -> Result<&dreamvm_ir::ExecutionInstruction, CounterLoopRejection> {
    execution
        .instructions()
        .iter()
        .find(|node| node.source.offset.index() == offset && node.is_reachable())
        .ok_or(CounterLoopRejection::Semantic)
}

fn counter_loop_marker(instruction: &Instruction) -> bool {
    matches!(
        instruction,
        Instruction::Label { .. } | Instruction::Line { .. } | Instruction::FuncInfo { .. }
    )
}

fn require_frame(
    node: &dreamvm_ir::ExecutionInstruction,
    expected: FrameState,
) -> Result<(), CounterLoopRejection> {
    match &node.reachability {
        InstructionReachability::Reachable(state)
            if state.frame == expected && state.active_handler.is_none() =>
        {
            Ok(())
        }
        InstructionReachability::Reachable(_) => Err(CounterLoopRejection::Unsupported),
        InstructionReachability::Unreachable | InstructionReachability::ProofDependent { .. } => {
            Err(CounterLoopRejection::Semantic)
        }
    }
}

fn require_effects(
    node: &dreamvm_ir::ExecutionInstruction,
    expected: &[SemanticEffectKind],
) -> Result<(), CounterLoopRejection> {
    if node.effects().len() != expected.len()
        || node
            .effects()
            .iter()
            .zip(expected)
            .any(|(actual, expected)| {
                actual.subsite != InstructionSubsite::Instruction || actual.kind != *expected
            })
    {
        return Err(CounterLoopRejection::Unsupported);
    }
    Ok(())
}

fn counter_zero_test(left: &Operand, right: &Operand) -> bool {
    matches!(
        (left, right),
        (Operand::Register(Register::X(1)), Operand::Literal(value))
            if matches!(value.as_ref(), ModuleValue::Small(0))
    ) || matches!(
        (left, right),
        (Operand::Literal(value), Operand::Register(Register::X(1)))
            if matches!(value.as_ref(), ModuleValue::Small(0))
    )
}

fn unique_action_target(
    node: &dreamvm_ir::ExecutionInstruction,
    predicate: impl Fn(&ControlFlowEdgeKind) -> bool,
) -> Result<Option<usize>, CounterLoopRejection> {
    if node.actions().iter().any(|action| {
        action.source.source() != node.source
            || action.source.subsite() != InstructionSubsite::Instruction
    }) {
        return Err(CounterLoopRejection::Semantic);
    }
    let mut found = None;
    for action in node
        .actions()
        .iter()
        .filter(|action| predicate(&action.kind))
    {
        if found.is_some() {
            return Err(CounterLoopRejection::Semantic);
        }
        found = Some(
            action
                .target
                .filter(|target| target.subsite() == InstructionSubsite::Instruction)
                .map(|target| target.offset().index()),
        );
    }
    found
        .flatten()
        .map(Some)
        .ok_or(CounterLoopRejection::Semantic)
}

fn require_fallthrough_to(
    execution: &CompilerExecutionIr,
    module: &DreamModule,
    node: &dreamvm_ir::ExecutionInstruction,
    expected: usize,
) -> Result<(), CounterLoopRejection> {
    if node.actions().len() != 1
        || normalized_counter_target(
            execution,
            module,
            unique_action_target(node, |kind| {
                matches!(kind, ControlFlowEdgeKind::FallThrough)
            })?,
        ) != Some(expected)
    {
        return Err(CounterLoopRejection::Semantic);
    }
    Ok(())
}

fn require_move(
    instruction: &Instruction,
    expected_source: Operand,
    expected_destination: Register,
) -> Result<(), CounterLoopRejection> {
    match instruction {
        Instruction::Move { src, dst }
            if *src == expected_source && *dst == expected_destination =>
        {
            Ok(())
        }
        _ => Err(CounterLoopRejection::Unsupported),
    }
}

fn require_return_action(
    node: &dreamvm_ir::ExecutionInstruction,
) -> Result<(), CounterLoopRejection> {
    if node.actions().len() == 1
        && node.actions()[0].source.source() == node.source
        && node.actions()[0].source.subsite() == InstructionSubsite::Instruction
        && matches!(&node.actions()[0].kind, ControlFlowEdgeKind::Return)
        && node.actions()[0].target.is_none()
    {
        Ok(())
    } else {
        Err(CounterLoopRejection::Semantic)
    }
}

fn require_external_call_actions(
    execution: &CompilerExecutionIr,
    module: &DreamModule,
    node: &dreamvm_ir::ExecutionInstruction,
    expected_return: usize,
) -> Result<(), CounterLoopRejection> {
    if node.actions().len() != 2
        || node.actions().iter().any(|action| {
            action.source.source() != node.source
                || action.source.subsite() != InstructionSubsite::Instruction
        })
    {
        return Err(CounterLoopRejection::Semantic);
    }
    let mut returned = false;
    let mut raised = false;
    for action in node.actions() {
        match &action.kind {
            ControlFlowEdgeKind::CallReturn {
                target: CallTarget::External { .. },
            } => {
                if returned {
                    return Err(CounterLoopRejection::Semantic);
                }
                if action
                    .target
                    .is_none_or(|target| target.subsite() != InstructionSubsite::Instruction)
                    || normalized_counter_target(
                        execution,
                        module,
                        action.target.map(|target| target.offset().index()),
                    ) != Some(expected_return)
                {
                    return Err(CounterLoopRejection::Semantic);
                }
                returned = true;
            }
            ControlFlowEdgeKind::ExceptionEscape if action.target.is_none() => raised = true,
            _ => return Err(CounterLoopRejection::Unsupported),
        }
    }
    if returned && raised {
        Ok(())
    } else {
        Err(CounterLoopRejection::Semantic)
    }
}

fn require_arithmetic_actions(
    execution: &CompilerExecutionIr,
    module: &DreamModule,
    node: &dreamvm_ir::ExecutionInstruction,
    expected_completion: usize,
) -> Result<(), CounterLoopRejection> {
    if node.actions().len() != 2
        || node.actions().iter().any(|action| {
            action.source.source() != node.source
                || action.source.subsite() != InstructionSubsite::Instruction
        })
    {
        return Err(CounterLoopRejection::Semantic);
    }
    let mut completed = false;
    let mut raised = false;
    for action in node.actions() {
        match &action.kind {
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::RuntimeCompletion,
            } => {
                if action
                    .target
                    .is_none_or(|target| target.subsite() != InstructionSubsite::Instruction)
                    || normalized_counter_target(
                        execution,
                        module,
                        action.target.map(|target| target.offset().index()),
                    ) != Some(expected_completion)
                {
                    return Err(CounterLoopRejection::Semantic);
                }
                completed = true;
            }
            ControlFlowEdgeKind::ExceptionEscape if action.target.is_none() => raised = true,
            _ => return Err(CounterLoopRejection::Unsupported),
        }
    }
    if completed && raised {
        Ok(())
    } else {
        Err(CounterLoopRejection::Semantic)
    }
}

fn require_self_tail_action(
    node: &dreamvm_ir::ExecutionInstruction,
    entry: Label,
) -> Result<(), CounterLoopRejection> {
    if node.actions().len() != 1 {
        return Err(CounterLoopRejection::Semantic);
    }
    match &node.actions()[0] {
        action
            if action.source.source() == node.source
                && action.source.subsite() == InstructionSubsite::Instruction
                && action.target.is_none()
                && matches!(
                    &action.kind,
                    ControlFlowEdgeKind::TailTransfer {
                        target: CallTarget::Local { label, arity: 2 }
                    } if *label == entry
                ) =>
        {
            Ok(())
        }
        _ => Err(CounterLoopRejection::Semantic),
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

/// Bind actual tuple/map source and produce the plan used by its emitter.
/// Tail calls escape before their original debit. Frames, handlers and backward
/// control edges refuse in this cut.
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
    let mut sites = Vec::new();
    sites
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| TermControlRejection::Storage)?;
    for node in execution.instructions() {
        let InstructionReachability::Reachable(state) = &node.reachability else {
            continue;
        };
        if state.active_handler.is_some() || state.frame != dreamvm_ir::FrameState::NoFrame {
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
        let operation = match instruction {
            Instruction::Label { .. }
            | Instruction::Line { .. }
            | Instruction::DebugLine { .. }
            | Instruction::FuncInfo { .. }
            | Instruction::Jump { .. } => None,
            Instruction::CallOnly { .. } => None,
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
                ControlFlowEdgeKind::BranchFailure => failure = target,
                ControlFlowEdgeKind::Return
                | ControlFlowEdgeKind::ExceptionEscape
                | ControlFlowEdgeKind::Resume { .. } => {}
                _ => return Err(TermControlRejection::Unsupported),
            }
        }
        // Original source order is the only directory; no numeric runtime selector is minted.
        let target_ordinal = |target: usize| -> Result<u32, TermControlRejection> {
            if target <= node.source.offset.index() {
                return Err(TermControlRejection::Unsupported);
            }
            let ordinal = execution
                .instructions()
                .iter()
                .filter(|node| node.is_reachable())
                .position(|candidate| candidate.source.offset.index() == target)
                .ok_or(TermControlRejection::Semantic)?;
            u32::try_from(ordinal).map_err(|_| TermControlRejection::Storage)
        };
        let success = success.map(target_ordinal).transpose()?;
        let failure = match failure {
            Some(target)
                if matches!(
                    module.instructions.get(target),
                    Some(Instruction::FuncInfo { .. })
                ) =>
            {
                None
            }
            target => target.map(target_ordinal).transpose()?,
        };
        let flow = if matches!(instruction, Instruction::CallOnly { .. }) {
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
            opcode_debit: u32::from(operation == Some(TermControlOperation::Return)),
            poll_before_operation: operation.is_some()
                || matches!(instruction, Instruction::CallOnly { .. }),
        });
    }
    let entry_ip = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(TermControlRejection::Semantic)?;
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
    use sha2::{Digest, Sha256};
    let execution_digest =
        crate::integer_recursion_before_instruction::term_control_execution_fingerprint(&execution)
            .map_err(|_| TermControlRejection::Unsupported)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.term-control.plan.v2\0");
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
    let fingerprint = digest.finalize().into();
    Ok(TermControlPlan {
        execution,
        sites,
        entry,
        read_spans,
        fingerprint,
    })
}
