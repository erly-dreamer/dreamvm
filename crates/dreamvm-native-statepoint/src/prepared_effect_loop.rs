//! Source-derived plans for one closed scalar loop with a canonical BIF effect.
//!
//! This plan owns no term words, heap references, runtime BIF handles, or
//! process state. It binds the source operations and their logical X/Y roles
//! to one exact compiler execution IR. A consumer must still join the static
//! BIF target to its runtime table and retain the original dispatcher as the
//! authority for routing, reduction cost, postludes, and settlement.

use std::collections::VecDeque;

use dreamvm_ir::{
    CompilerExecutionIr, ControlFlowEdgeKind, DreamModule, ExecutionAction, FrameState,
    FrameTransfer, FunctionIr, Instruction, InstructionOffset, InstructionReachability,
    InstructionSource, InstructionSubsite, ModuleAtomIndex, ModuleValue, Operand, Register,
    XRegisterClobber,
};
use dreamvm_term::BifSymbolizer;
use sha2::{Digest, Sha256};

use crate::{
    InitializedIntegerWords, IntegerRecursionInitializationRejection,
    integer_recursion_before_instruction::term_control_execution_fingerprint,
    prove_integer_recursion_initialization,
};

const INSTRUCTION_LIMIT: usize = 4096;
const WORK_LIMIT: usize = 1_000_000;
const X_REGISTER_LIMIT: usize = 16;
const Y_REGISTER_LIMIT: usize = 2;
const REGISTER_COUNT: usize = X_REGISTER_LIMIT + Y_REGISTER_LIMIT;

/// Supported source guard form in a prepared-effect loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedEffectLoopGuard {
    /// Exact term equality guard.
    IsEqExact,
    /// Integer type guard.
    IsInteger,
    /// BEAM term-order greater-or-equal guard.
    IsGe,
    /// BEAM term-order less-than guard.
    IsLt,
}

/// Source operation class retained for one exact instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedEffectLoopOperation {
    /// Source marker with no machine operation.
    Marker,
    /// Register or literal move.
    Move,
    /// Conditional source guard.
    Guard(PreparedEffectLoopGuard),
    /// Open the exact two-slot source frame.
    Allocate,
    /// The one canonical static external effect call.
    CallExt,
    /// Checked `erlang:-/2` with a Small one as its right operand.
    SmallSubtract,
    /// Close the exact two-slot source frame.
    Deallocate,
    /// Same-function source-atomic tail call to the plan entry.
    CallOnly,
    /// Function return.
    Return,
    /// Direct local jump.
    Jump,
}

/// Exact source target in the ordered reachable-site directory.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedEffectLoopTarget {
    /// A reachable instruction in this function.
    Site(u32),
    /// The original operation exits the analyzed function or raises.
    OriginalExit,
}

/// Small symbolic value in the source-proven X/Y role map.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PreparedEffectLoopValue {
    /// One current function argument, before any loop-carried decrement.
    Argument(u16),
    /// An exact small literal.
    Small(i64),
    /// An atom in the source module's portable atom image.
    Atom(ModuleAtomIndex),
    /// The empty-list literal.
    Nil,
    /// Result written by the one CallExt source operation.
    EffectResult,
    /// Result of subtracting Small(1) from the named current argument.
    CounterMinusOne(u16),
}

/// Source-derived symbolic register roles immediately before one instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedEffectLoopRegisterState {
    values: [Option<PreparedEffectLoopValue>; REGISTER_COUNT],
}

impl PreparedEffectLoopRegisterState {
    /// Resolve a role for one bounded X or Y register.
    pub fn value(&self, register: Register) -> Option<PreparedEffectLoopValue> {
        register_slot(register).and_then(|slot| self.values.get(slot).copied().flatten())
    }

    fn set(&mut self, register: Register, value: Option<PreparedEffectLoopValue>) -> bool {
        let Some(slot) = register_slot(register) else {
            return false;
        };
        self.values[slot] = value;
        true
    }

    fn clear_y(&mut self, slots: u16) {
        for index in 0..usize::from(slots).min(Y_REGISTER_LIMIT) {
            self.values[X_REGISTER_LIMIT + index] = None;
        }
    }

    fn resource_is_present(&self, resource: PreparedEffectLoopValue) -> bool {
        self.values.contains(&Some(resource))
    }
}

/// Exact static CallExt target resolved from the source module image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PreparedEffectLoopCallTarget {
    source: InstructionSource,
    module: Box<str>,
    function: Box<str>,
    arity: u32,
}

impl PreparedEffectLoopCallTarget {
    /// Exact CallExt source instruction.
    pub const fn source(&self) -> InstructionSource {
        self.source
    }

    /// Canonical external module name.
    pub fn module(&self) -> &str {
        &self.module
    }

    /// Canonical external function name.
    pub fn function(&self) -> &str {
        &self.function
    }

    /// Exact external function arity.
    pub const fn arity(&self) -> u32 {
        self.arity
    }
}

/// Ordered plan boundary ordinals for one accepted loop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedEffectLoopShape {
    /// Entry equality guard separating the base clause from the loop.
    pub entry_guard: u32,
    /// First source site on the loop edge from `entry_guard`.
    pub loop_entry: u32,
    /// The exact taken two-slot Allocate source.
    pub allocate: u32,
    /// The one external effect source.
    pub effect_call: u32,
    /// The checked Small decrement source.
    pub small_decrement: u32,
    /// The exact paired two-slot Deallocate source.
    pub deallocate: u32,
    /// The source-atomic self-tail edge back to function entry.
    pub backedge: u32,
    /// The base-clause Return source.
    pub base_return: u32,
    /// Function argument updated by the checked decrement.
    pub count_argument: u16,
    /// Function argument supplying CallExt X0 and the canonical resource Ref.
    pub resource_argument: u16,
    /// Function arity carried across the same-function tail edge.
    pub arity: u32,
    /// Source frame extent opened by Allocate and closed before the backedge.
    pub frame_slots: u16,
}

/// Source-derived locations of the canonical Ref around the effect.
///
/// Bits 0..16 name X0..X15 and bits 16..18 name Y0..Y1. These are register
/// indices only. Consumers must resolve them through the original process
/// owner and keep the actual Ref in canonical process roots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedEffectLoopResourceRootRecipe {
    /// Function argument whose Ref is consumed by the external effect.
    pub argument: u16,
    /// Logical frame at the effect source.
    pub call_frame: FrameState,
    /// Registers carrying the Ref immediately before the effect.
    pub before_call_registers: u32,
    /// Registers carrying the Ref at the successful effect successor.
    pub after_call_registers: u32,
    /// Logical frame at the successful effect successor.
    pub after_call_frame: FrameState,
    /// Registers carrying the Ref immediately before the self-tail edge.
    pub before_tail_registers: u32,
    /// Function argument slot receiving the Ref at the tail edge.
    pub tail_argument: u16,
}

/// One source-bound operation and its exact semantic successors.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PreparedEffectLoopSite {
    /// Exact source instruction identity.
    pub source: InstructionSource,
    /// Dense ordinal in source order among reachable instructions.
    pub ordinal: u32,
    /// Instruction class checked against the bound source.
    pub operation: PreparedEffectLoopOperation,
    /// Successful source successor, when the operation has one.
    pub success: Option<PreparedEffectLoopTarget>,
    /// Original failure/exception successor, when the source has one.
    pub failure: Option<PreparedEffectLoopTarget>,
    /// Logical source frame before the instruction executes.
    pub pre_frame: FrameState,
    /// Exact initialized-term proof at the source.
    pub initialized: InitializedIntegerWords,
    /// Source-derived symbolic X/Y values before the instruction.
    pub registers_before: PreparedEffectLoopRegisterState,
}

/// Typed source-plan rejection, distinct from runtime admission and effects.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PreparedEffectLoopRejection {
    /// Function identity, source binding, or action graph is inconsistent.
    #[error("prepared-effect loop source or control flow is inconsistent")]
    Semantic,
    /// A reachable source instruction or loop shape is outside the closed plan.
    #[error("prepared-effect loop contains an unsupported source operation")]
    Unsupported,
    /// An operand lacks a source-derived initialization or role proof.
    #[error("prepared-effect loop source operand is not proven initialized")]
    Initialization,
    /// The source BIF identity could not be resolved canonically.
    #[error("prepared-effect loop source BIF identity is unresolved")]
    BifIdentity,
    /// Bounded source-plan storage or deterministic work was exhausted.
    #[error("prepared-effect loop plan exceeds its resource bound")]
    Storage,
}

/// Owned source plan for a complete scalar loop with one canonical BIF effect.
///
/// It carries source roles and operation identities only. It has no native
/// entry, BIF capability, process reference, heap word, or runtime root slot.
pub struct PreparedEffectLoopPlan {
    execution: CompilerExecutionIr,
    sites: Box<[PreparedEffectLoopSite]>,
    entry: u32,
    shape: PreparedEffectLoopShape,
    resource_root: PreparedEffectLoopResourceRootRecipe,
    call_target: PreparedEffectLoopCallTarget,
    tail_arguments: Box<[PreparedEffectLoopValue]>,
    fingerprint: [u8; 32],
}

impl PreparedEffectLoopPlan {
    /// Exact compiler execution IR retained by this source plan.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }

    /// Reachable source sites in canonical source order.
    pub fn sites(&self) -> &[PreparedEffectLoopSite] {
        &self.sites
    }

    /// Plan entry ordinal in the reachable source directory.
    pub const fn entry(&self) -> u32 {
        self.entry
    }

    /// Exact structural ordinals and loop-carried function arguments.
    pub const fn shape(&self) -> PreparedEffectLoopShape {
        self.shape
    }

    /// Exact source-derived Ref-root transfer around the effect and tail edge.
    pub const fn resource_root_recipe(&self) -> PreparedEffectLoopResourceRootRecipe {
        self.resource_root
    }

    /// Exact static external call target selected by the source.
    pub const fn call_target(&self) -> &PreparedEffectLoopCallTarget {
        &self.call_target
    }

    /// Simultaneous X-register roles transferred by the self-tail edge.
    pub fn tail_arguments(&self) -> &[PreparedEffectLoopValue] {
        &self.tail_arguments
    }

    /// Canonical source and plan commitment; grants no runtime authority.
    pub const fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// Requested retained heap payload, excluding allocator metadata.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .len()
            .checked_mul(core::mem::size_of::<PreparedEffectLoopSite>())?;
        let tail = self
            .tail_arguments
            .len()
            .checked_mul(core::mem::size_of::<PreparedEffectLoopValue>())?;
        let target = self
            .call_target
            .module
            .len()
            .checked_add(self.call_target.function.len())?;
        let execution = crate::integer_recursion_before_instruction::execution_retained_heap_bytes(
            &self.execution,
        )?;
        u64::try_from(sites.checked_add(tail)?.checked_add(target)?)
            .ok()?
            .checked_add(execution)
    }
}

/// Build a source plan for the bounded prepared-effect loop family.
///
/// The producer admits the actual two-slot allocate/call/decrement/deallocate
/// self-tail shape. It does not select by module, function, benchmark, or BIF
/// name. The selected BIF provider must separately prove that its exact MFA
/// has a prepared-effect contract. The symbolizer is used only to ensure the
/// cached source BIF references resolve to the source MFA and to identify the
/// primitive subtraction.
///
/// # Errors
/// Returns a typed source, control-flow, initialization, identity, or bounded
/// storage rejection.
pub fn prepare_prepared_effect_loop_plan(
    module: &DreamModule,
    function: &FunctionIr,
    symbolizer: &impl BifSymbolizer,
) -> Result<PreparedEffectLoopPlan, PreparedEffectLoopRejection> {
    prepare_plan(module, function, symbolizer)
}

fn prepare_plan(
    module: &DreamModule,
    function: &FunctionIr,
    symbolizer: &impl BifSymbolizer,
) -> Result<PreparedEffectLoopPlan, PreparedEffectLoopRejection> {
    let canonical_function = module
        .functions
        .iter()
        .find(|candidate| {
            candidate.entry == function.entry
                && candidate.name == function.name
                && candidate.arity == function.arity
        })
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    if canonical_function.arity != 2 {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let facts = module
        .analyze_function(canonical_function)
        .map_err(|_| PreparedEffectLoopRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let binding = execution
        .bind(module)
        .map_err(|_| PreparedEffectLoopRejection::Semantic)?;
    let initialization = prove_integer_recursion_initialization(module, canonical_function)
        .map_err(map_initialization_rejection)?;
    if execution.instructions().len() > INSTRUCTION_LIMIT {
        return Err(PreparedEffectLoopRejection::Storage);
    }
    let entry_ip = module
        .label_offsets
        .get(&canonical_function.entry)
        .copied()
        .ok_or(PreparedEffectLoopRejection::Semantic)?;

    let mut source_ordinals = vec![None; execution.instructions().len()];
    let start = execution.instruction_range().start.index();
    let mut sites = Vec::new();
    let mut source_instructions = Vec::new();
    sites
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| PreparedEffectLoopRejection::Storage)?;
    source_instructions
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| PreparedEffectLoopRejection::Storage)?;
    for node in execution.instructions() {
        let state = match &node.reachability {
            InstructionReachability::Unreachable => continue,
            InstructionReachability::Reachable(state) => *state,
            InstructionReachability::ProofDependent { .. } => {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
        };
        if state.active_handler.is_some()
            || !matches!(
                state.frame,
                FrameState::NoFrame | FrameState::Open { slots: 2 }
            )
        {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
        let initialized = initialization
            .at(node.source)
            .ok_or(PreparedEffectLoopRejection::Initialization)?;
        if node
            .term_uses()
            .iter()
            .any(|register| !initialized.contains(*register))
        {
            return Err(PreparedEffectLoopRejection::Initialization);
        }
        let instruction = binding
            .resolve_node(node)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        let operation = classify_instruction(instruction)?;
        if matches!(instruction, Instruction::Allocate { stack_need, .. } if *stack_need != 2)
            || matches!(instruction, Instruction::Deallocate { n } if *n != 2)
        {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
        let ordinal =
            u32::try_from(sites.len()).map_err(|_| PreparedEffectLoopRejection::Storage)?;
        let local = node
            .source
            .offset
            .index()
            .checked_sub(start)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        let slot = source_ordinals
            .get_mut(local)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        *slot = Some(ordinal);
        sites.push(PreparedEffectLoopSite {
            source: node.source,
            ordinal,
            operation,
            success: None,
            failure: None,
            pre_frame: state.frame,
            initialized,
            registers_before: PreparedEffectLoopRegisterState {
                values: [None; REGISTER_COUNT],
            },
        });
        source_instructions.push(instruction);
    }
    if sites.is_empty() {
        return Err(PreparedEffectLoopRejection::Semantic);
    }

    let ordinal_for = |offset: InstructionOffset| -> Result<PreparedEffectLoopTarget, PreparedEffectLoopRejection> {
        let local = offset
            .index()
            .checked_sub(start)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        source_ordinals
            .get(local)
            .and_then(|ordinal| *ordinal)
            .map(PreparedEffectLoopTarget::Site)
            .ok_or(PreparedEffectLoopRejection::Semantic)
    };
    for node in execution
        .instructions()
        .iter()
        .filter(|node| !matches!(&node.reachability, InstructionReachability::Unreachable))
    {
        let Some(site_ordinal) = source_ordinals
            .get(node.source.offset.index().saturating_sub(start))
            .and_then(|ordinal| *ordinal)
        else {
            continue;
        };
        let ordinal =
            usize::try_from(site_ordinal).map_err(|_| PreparedEffectLoopRejection::Semantic)?;
        let site = sites
            .get_mut(ordinal)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        let instruction = source_instructions[ordinal];
        if let Instruction::CallOnly { arity, label } = instruction {
            let target = module
                .label_offsets
                .get(label)
                .copied()
                .ok_or(PreparedEffectLoopRejection::Semantic)?;
            if target == entry_ip && *arity == canonical_function.arity {
                site.success = Some(ordinal_for(InstructionOffset::new(target))?);
                continue;
            }
        }
        for action in node.actions() {
            if action.source.subsite() != InstructionSubsite::Instruction {
                return Err(PreparedEffectLoopRejection::Semantic);
            }
            let target = match action.target {
                Some(target)
                    if target.function() == execution.source
                        && target.subsite() == InstructionSubsite::Instruction =>
                {
                    Some(ordinal_for(target.offset())?)
                }
                Some(_) => Some(PreparedEffectLoopTarget::OriginalExit),
                None => None,
            };
            match &action.kind {
                ControlFlowEdgeKind::FallThrough
                | ControlFlowEdgeKind::Jump
                | ControlFlowEdgeKind::CallReturn { .. }
                | ControlFlowEdgeKind::Resume {
                    kind: dreamvm_ir::ResumeKind::RuntimeCompletion,
                } => set_edge(&mut site.success, target)?,
                ControlFlowEdgeKind::BranchFailure => set_edge(
                    &mut site.failure,
                    Some(target.unwrap_or(PreparedEffectLoopTarget::OriginalExit)),
                )?,
                ControlFlowEdgeKind::ExceptionEscape => set_edge(
                    &mut site.failure,
                    Some(PreparedEffectLoopTarget::OriginalExit),
                )?,
                ControlFlowEdgeKind::ExceptionToHandler { .. } => {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                ControlFlowEdgeKind::Return
                | ControlFlowEdgeKind::TailTransfer { .. }
                | ControlFlowEdgeKind::Resume { .. } => {}
                ControlFlowEdgeKind::SelectCase { .. } | ControlFlowEdgeKind::SelectDefault => {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
        }
    }

    let entry = ordinal_for(InstructionOffset::new(entry_ip))?;
    let PreparedEffectLoopTarget::Site(entry) = entry else {
        return Err(PreparedEffectLoopRejection::Semantic);
    };
    let mut shape = find_shape(
        module,
        canonical_function,
        entry_ip,
        &sites,
        &source_instructions,
        symbolizer,
    )?;
    let (registers, tail_arguments, resource_argument, count_argument) = derive_register_roles(
        &execution,
        canonical_function,
        &sites,
        &source_instructions,
        &source_ordinals,
        start,
        entry,
        shape,
    )?;
    shape.count_argument = count_argument;
    shape.resource_argument = resource_argument;
    for (site, state) in sites.iter_mut().zip(registers) {
        site.registers_before = state.ok_or(PreparedEffectLoopRejection::Initialization)?;
    }
    let effect_site = sites
        .get(shape.effect_call as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    if effect_site.registers_before.value(Register::X(0))
        != Some(PreparedEffectLoopValue::Argument(shape.resource_argument))
        || effect_site.registers_before.value(Register::X(1))
            != Some(PreparedEffectLoopValue::Small(1))
        || effect_site.registers_before.value(Register::X(2))
            != Some(PreparedEffectLoopValue::Small(1))
    {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let resource_root = validate_resource_root_recipe(&sites, shape, &tail_arguments)?;

    let call_site = sites
        .get(shape.effect_call as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let Instruction::CallExt { arity, dest } = source_instructions[shape.effect_call as usize]
    else {
        return Err(PreparedEffectLoopRejection::Semantic);
    };
    let source_module = module
        .atom(dest.module)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let source_function = module
        .atom(dest.function)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let call_target = PreparedEffectLoopCallTarget {
        source: call_site.source,
        module: source_module.as_str().into(),
        function: source_function.as_str().into(),
        arity: *arity,
    };

    let fingerprint = prepared_effect_loop_fingerprint(
        &execution,
        &sites,
        entry,
        shape,
        &call_target,
        &tail_arguments,
        module,
    )?;
    Ok(PreparedEffectLoopPlan {
        execution,
        sites: sites.into_boxed_slice(),
        entry,
        shape,
        resource_root,
        call_target,
        tail_arguments: tail_arguments.into_boxed_slice(),
        fingerprint,
    })
}

fn register_slot(register: Register) -> Option<usize> {
    match register {
        Register::X(index) if usize::from(index) < X_REGISTER_LIMIT => Some(usize::from(index)),
        Register::Y(index) if usize::from(index) < Y_REGISTER_LIMIT => {
            Some(X_REGISTER_LIMIT + usize::from(index))
        }
        Register::X(_) | Register::Y(_) => None,
    }
}

fn map_initialization_rejection(
    rejection: IntegerRecursionInitializationRejection,
) -> PreparedEffectLoopRejection {
    match rejection {
        IntegerRecursionInitializationRejection::Storage => PreparedEffectLoopRejection::Storage,
        IntegerRecursionInitializationRejection::Semantic => PreparedEffectLoopRejection::Semantic,
        _ => PreparedEffectLoopRejection::Initialization,
    }
}

fn classify_instruction(
    instruction: &Instruction,
) -> Result<PreparedEffectLoopOperation, PreparedEffectLoopRejection> {
    use Instruction as I;
    match instruction {
        I::FuncInfo { .. } | I::Label { .. } | I::Line { .. } | I::DebugLine { .. } => {
            Ok(PreparedEffectLoopOperation::Marker)
        }
        I::Move { .. } => Ok(PreparedEffectLoopOperation::Move),
        I::IsEqExact { .. } => Ok(PreparedEffectLoopOperation::Guard(
            PreparedEffectLoopGuard::IsEqExact,
        )),
        I::IsInteger { .. } => Ok(PreparedEffectLoopOperation::Guard(
            PreparedEffectLoopGuard::IsInteger,
        )),
        I::IsGe { .. } => Ok(PreparedEffectLoopOperation::Guard(
            PreparedEffectLoopGuard::IsGe,
        )),
        I::IsLt { .. } => Ok(PreparedEffectLoopOperation::Guard(
            PreparedEffectLoopGuard::IsLt,
        )),
        I::Allocate { .. } => Ok(PreparedEffectLoopOperation::Allocate),
        I::CallExt { .. } => Ok(PreparedEffectLoopOperation::CallExt),
        I::GcBif2 { .. } => Ok(PreparedEffectLoopOperation::SmallSubtract),
        I::Deallocate { .. } => Ok(PreparedEffectLoopOperation::Deallocate),
        I::CallOnly { .. } => Ok(PreparedEffectLoopOperation::CallOnly),
        I::Return => Ok(PreparedEffectLoopOperation::Return),
        I::Jump { .. } => Ok(PreparedEffectLoopOperation::Jump),
        _ => Err(PreparedEffectLoopRejection::Unsupported),
    }
}

fn set_edge(
    edge: &mut Option<PreparedEffectLoopTarget>,
    target: Option<PreparedEffectLoopTarget>,
) -> Result<(), PreparedEffectLoopRejection> {
    let Some(target) = target else {
        return Err(PreparedEffectLoopRejection::Semantic);
    };
    match edge {
        Some(existing) if *existing != target => Err(PreparedEffectLoopRejection::Unsupported),
        Some(_) => Ok(()),
        None => {
            *edge = Some(target);
            Ok(())
        }
    }
}

fn find_shape(
    module: &DreamModule,
    function: &FunctionIr,
    entry_ip: usize,
    sites: &[PreparedEffectLoopSite],
    instructions: &[&Instruction],
    symbolizer: &impl BifSymbolizer,
) -> Result<PreparedEffectLoopShape, PreparedEffectLoopRejection> {
    if sites.len() != instructions.len() {
        return Err(PreparedEffectLoopRejection::Semantic);
    }
    let mut allocate = None;
    let mut effect_call = None;
    let mut small_decrement = None;
    let mut deallocate = None;
    let mut backedge = None;
    let mut base_return = None;
    let mut entry_guard = None;
    let mut frame_slots = None;
    let mut effect_count = 0usize;
    let mut return_count = 0usize;

    for (index, (site, instruction)) in sites.iter().zip(instructions).enumerate() {
        match (site.operation, *instruction) {
            (PreparedEffectLoopOperation::Allocate, Instruction::Allocate { stack_need, live }) => {
                if *stack_need != 2 || *live > 16 || allocate.replace(site.ordinal).is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                frame_slots = Some(*stack_need);
            }
            (PreparedEffectLoopOperation::CallExt, Instruction::CallExt { arity, dest }) => {
                effect_count += 1;
                if *arity != 3 || dest.arity != *arity || dest.process_bif_index().is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                let bif = dest
                    .bif_ref()
                    .ok_or(PreparedEffectLoopRejection::BifIdentity)?;
                let mfa = symbolizer
                    .symbolize_bif(bif)
                    .ok_or(PreparedEffectLoopRejection::BifIdentity)?;
                let source_module = module
                    .atom(dest.module)
                    .ok_or(PreparedEffectLoopRejection::Semantic)?;
                let source_function = module
                    .atom(dest.function)
                    .ok_or(PreparedEffectLoopRejection::Semantic)?;
                if mfa.module != *source_module
                    || mfa.function != *source_function
                    || mfa.arity != *arity
                {
                    return Err(PreparedEffectLoopRejection::BifIdentity);
                }
                if effect_call.replace(site.ordinal).is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (
                PreparedEffectLoopOperation::SmallSubtract,
                Instruction::GcBif2 { bif, a, b, dst, .. },
            ) => {
                let mfa = symbolizer
                    .symbolize_bif(*bif)
                    .ok_or(PreparedEffectLoopRejection::BifIdentity)?;
                if mfa.module.as_str() != "erlang"
                    || mfa.function.as_str() != "-"
                    || mfa.arity != 2
                    || !matches!(
                        a,
                        Operand::Register(Register::Y(_)) | Operand::Register(Register::X(_))
                    )
                    || !matches!(b, Operand::Literal(value) if **value == ModuleValue::Small(1))
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                if small_decrement.replace(site.ordinal).is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                if !matches!(dst, Register::X(_)) {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (PreparedEffectLoopOperation::Deallocate, Instruction::Deallocate { n }) => {
                if *n != 2
                    || site.pre_frame != (FrameState::Open { slots: 2 })
                    || deallocate.replace(site.ordinal).is_some()
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (PreparedEffectLoopOperation::CallOnly, Instruction::CallOnly { arity, label }) => {
                let target = module
                    .label_offsets
                    .get(label)
                    .copied()
                    .ok_or(PreparedEffectLoopRejection::Semantic)?;
                if target != entry_ip
                    || *arity != function.arity
                    || site.pre_frame != FrameState::NoFrame
                    || !module.is_source_atomic_tail_call_deallocation(
                        site.source
                            .offset
                            .index()
                            .checked_sub(1)
                            .ok_or(PreparedEffectLoopRejection::Semantic)?,
                    )
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                let prior = index
                    .checked_sub(1)
                    .ok_or(PreparedEffectLoopRejection::Unsupported)?;
                if !matches!(
                    instructions.get(prior),
                    Some(Instruction::Deallocate { n: 2 })
                ) || backedge.replace(site.ordinal).is_some()
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (PreparedEffectLoopOperation::Return, Instruction::Return) => {
                return_count += 1;
                if base_return.replace(site.ordinal).is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (
                PreparedEffectLoopOperation::Guard(PreparedEffectLoopGuard::IsEqExact),
                Instruction::IsEqExact { a, b, .. },
            ) => {
                let zero_guard = matches!((a, b),
                    (Operand::Register(_), Operand::Literal(value))
                    | (Operand::Literal(value), Operand::Register(_))
                    if **value == ModuleValue::Small(0));
                if zero_guard && entry_guard.replace(site.ordinal).is_some() {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
            (_, Instruction::Move { .. })
            | (_, Instruction::IsEqExact { .. })
            | (_, Instruction::IsInteger { .. })
            | (_, Instruction::IsGe { .. })
            | (_, Instruction::IsLt { .. })
            | (_, Instruction::Label { .. })
            | (_, Instruction::Line { .. })
            | (_, Instruction::DebugLine { .. })
            | (_, Instruction::FuncInfo { .. })
            | (_, Instruction::Jump { .. }) => {}
            _ => return Err(PreparedEffectLoopRejection::Semantic),
        }
    }

    let allocate = allocate.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let effect_call = effect_call.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let small_decrement = small_decrement.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let deallocate = deallocate.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let backedge = backedge.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let base_return = base_return.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    let entry_guard = entry_guard.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    if effect_count != 1 || return_count != 1 || function.arity != 2 {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let guard = sites
        .get(entry_guard as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let loop_entry = allocate;
    let base_edge = guard.success.ok_or(PreparedEffectLoopRejection::Semantic)?;
    let loop_edge = guard.failure.ok_or(PreparedEffectLoopRejection::Semantic)?;
    if !reaches(sites, base_edge, base_return, None)
        || !reaches(sites, loop_edge, allocate, Some(backedge))
        || !reaches(
            sites,
            PreparedEffectLoopTarget::Site(allocate),
            effect_call,
            Some(backedge),
        )
        || !reaches(
            sites,
            PreparedEffectLoopTarget::Site(effect_call),
            small_decrement,
            Some(backedge),
        )
        || !reaches(
            sites,
            PreparedEffectLoopTarget::Site(small_decrement),
            deallocate,
            Some(backedge),
        )
        || !reaches(
            sites,
            PreparedEffectLoopTarget::Site(deallocate),
            backedge,
            Some(backedge),
        )
    {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    Ok(PreparedEffectLoopShape {
        entry_guard,
        loop_entry,
        allocate,
        effect_call,
        small_decrement,
        deallocate,
        backedge,
        base_return,
        count_argument: 0,
        resource_argument: 0,
        arity: function.arity,
        frame_slots: frame_slots.ok_or(PreparedEffectLoopRejection::Semantic)?,
    })
}

fn reaches(
    sites: &[PreparedEffectLoopSite],
    start: PreparedEffectLoopTarget,
    target: u32,
    stop_before: Option<u32>,
) -> bool {
    let mut seen = vec![false; sites.len()];
    let mut pending = VecDeque::from([start]);
    let mut budget = 0usize;
    while let Some(next) = pending.pop_front() {
        budget += 1;
        if budget > WORK_LIMIT {
            return false;
        }
        let PreparedEffectLoopTarget::Site(ordinal) = next else {
            continue;
        };
        if ordinal == target {
            return true;
        }
        if stop_before == Some(ordinal) {
            continue;
        }
        let Some(visited) = seen.get_mut(ordinal as usize) else {
            return false;
        };
        if *visited {
            continue;
        }
        *visited = true;
        let Some(site) = sites.get(ordinal as usize) else {
            return false;
        };
        if let Some(success) = site.success {
            pending.push_back(success);
        }
        if let Some(failure) = site.failure {
            pending.push_back(failure);
        }
    }
    false
}

// Site register states, tail arguments, resource argument, and count argument.
type DerivedRegisterRoles = (
    Vec<Option<PreparedEffectLoopRegisterState>>,
    Vec<PreparedEffectLoopValue>,
    u16,
    u16,
);

#[expect(
    clippy::too_many_arguments,
    reason = "exact function IR and opcode sites retain their separate source coordinates"
)]
fn derive_register_roles(
    execution: &CompilerExecutionIr,
    function: &FunctionIr,
    sites: &[PreparedEffectLoopSite],
    instructions: &[&Instruction],
    source_ordinals: &[Option<u32>],
    source_start: usize,
    entry_ordinal: u32,
    shape: PreparedEffectLoopShape,
) -> Result<DerivedRegisterRoles, PreparedEffectLoopRejection> {
    let mut states = vec![None; sites.len()];
    let mut entry = PreparedEffectLoopRegisterState {
        values: [None; REGISTER_COUNT],
    };
    for index in 0..function.arity {
        if !entry.set(
            Register::X(
                u16::try_from(index).map_err(|_| PreparedEffectLoopRejection::Unsupported)?,
            ),
            Some(PreparedEffectLoopValue::Argument(
                u16::try_from(index).map_err(|_| PreparedEffectLoopRejection::Unsupported)?,
            )),
        ) {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
    }
    let entry_site =
        usize::try_from(entry_ordinal).map_err(|_| PreparedEffectLoopRejection::Semantic)?;
    let entry_initialized = sites
        .get(entry_site)
        .ok_or(PreparedEffectLoopRejection::Semantic)?
        .initialized;
    states[entry_site] = Some(restrict_initialized(entry, entry_initialized));
    let mut pending = VecDeque::from([entry_ordinal]);
    let mut work = 0usize;
    let mut tail_arguments = None;
    let mut resource_argument = None;
    let mut count_argument = None;
    while let Some(ordinal) = pending.pop_front() {
        work = work
            .checked_add(1)
            .ok_or(PreparedEffectLoopRejection::Storage)?;
        if work > WORK_LIMIT {
            return Err(PreparedEffectLoopRejection::Storage);
        }
        let index = usize::try_from(ordinal).map_err(|_| PreparedEffectLoopRejection::Semantic)?;
        let site = sites
            .get(index)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        let before = states[index].ok_or(PreparedEffectLoopRejection::Semantic)?;
        let instruction = *instructions
            .get(index)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        if ordinal == shape.entry_guard {
            let argument = zero_guard_argument(&before, instruction)?;
            count_argument = Some(argument);
        }
        if ordinal == shape.effect_call {
            let resource = before
                .value(Register::X(0))
                .ok_or(PreparedEffectLoopRejection::Initialization)?;
            if let PreparedEffectLoopValue::Argument(argument) = resource {
                // The concrete resource position is source-derived below.
                if argument >= function.arity as u16 {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                resource_argument = Some(argument);
            } else {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
        }
        if ordinal == shape.backedge {
            if let Instruction::CallOnly { arity, .. } = instruction {
                if *arity != function.arity {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                let mut transferred = Vec::new();
                transferred
                    .try_reserve_exact(
                        usize::try_from(*arity)
                            .map_err(|_| PreparedEffectLoopRejection::Storage)?,
                    )
                    .map_err(|_| PreparedEffectLoopRejection::Storage)?;
                for argument in 0..*arity {
                    let register = Register::X(
                        u16::try_from(argument)
                            .map_err(|_| PreparedEffectLoopRejection::Unsupported)?,
                    );
                    transferred.push(
                        before
                            .value(register)
                            .ok_or(PreparedEffectLoopRejection::Initialization)?,
                    );
                }
                let count_argument = count_argument.ok_or(PreparedEffectLoopRejection::Semantic)?;
                let count = transferred.get(count_argument as usize).copied();
                if count != Some(PreparedEffectLoopValue::CounterMinusOne(count_argument)) {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                let resource = resource_argument.ok_or(PreparedEffectLoopRejection::Unsupported)?;
                if transferred.get(resource as usize)
                    != Some(&PreparedEffectLoopValue::Argument(resource))
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                if tail_arguments
                    .as_ref()
                    .is_some_and(|old| old != &transferred)
                {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                tail_arguments = Some(transferred);
                continue;
            }
            return Err(PreparedEffectLoopRejection::Semantic);
        }

        let node = execution
            .instruction(site.source.offset)
            .ok_or(PreparedEffectLoopRejection::Semantic)?;
        let mut saw_action = false;
        for action in node.actions() {
            saw_action = true;
            if action.source.source() != site.source
                || action.source.subsite() != InstructionSubsite::Instruction
            {
                return Err(PreparedEffectLoopRejection::Semantic);
            }
            let Some(target) = action.target else {
                continue;
            };
            if target.function() != execution.source {
                continue;
            }
            if target.subsite() != InstructionSubsite::Instruction {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
            let target_local = target
                .offset()
                .index()
                .checked_sub(source_start)
                .ok_or(PreparedEffectLoopRejection::Semantic)?;
            let target_ordinal = source_ordinals
                .get(target_local)
                .and_then(|ordinal| *ordinal)
                .ok_or(PreparedEffectLoopRejection::Semantic)?;
            if target_ordinal == entry_ordinal {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
            let next = transfer_register_roles(&before, instruction, action, count_argument)?;
            propagate_register_roles(target_ordinal, next, sites, &mut states, &mut pending)?;
        }
        if !saw_action && ordinal != shape.base_return {
            // A source exit is valid only when the shape or its exact action
            // graph already gives it terminal meaning.
            if !matches!(site.operation, PreparedEffectLoopOperation::Return) {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
        }
    }
    for site in sites {
        if states
            .get(site.ordinal as usize)
            .is_some_and(Option::is_none)
        {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
    }
    let tail_arguments = tail_arguments.ok_or(PreparedEffectLoopRejection::Unsupported)?;
    Ok((
        states,
        tail_arguments,
        resource_argument.ok_or(PreparedEffectLoopRejection::Unsupported)?,
        count_argument.ok_or(PreparedEffectLoopRejection::Unsupported)?,
    ))
}

fn zero_guard_argument(
    state: &PreparedEffectLoopRegisterState,
    instruction: &Instruction,
) -> Result<u16, PreparedEffectLoopRejection> {
    let Instruction::IsEqExact { a, b, .. } = instruction else {
        return Err(PreparedEffectLoopRejection::Semantic);
    };
    let register = match (a, b) {
        (Operand::Register(register), Operand::Literal(value))
        | (Operand::Literal(value), Operand::Register(register))
            if **value == ModuleValue::Small(0) =>
        {
            *register
        }
        _ => return Err(PreparedEffectLoopRejection::Unsupported),
    };
    match role_for_operand(state, &Operand::Register(register))? {
        PreparedEffectLoopValue::Argument(argument) => Ok(argument),
        _ => Err(PreparedEffectLoopRejection::Unsupported),
    }
}

fn transfer_register_roles(
    before: &PreparedEffectLoopRegisterState,
    instruction: &Instruction,
    action: &ExecutionAction,
    count_argument: Option<u16>,
) -> Result<PreparedEffectLoopRegisterState, PreparedEffectLoopRejection> {
    let mut after = *before;
    if let XRegisterClobber::From(first) = action.transfer.x_clobber {
        for index in usize::try_from(first).unwrap_or(usize::MAX)..X_REGISTER_LIMIT {
            after.set(Register::X(index as u16), None);
        }
    }
    match &action.transfer.frame {
        FrameTransfer::Preserve => {}
        FrameTransfer::Open { slots } if *slots as usize <= Y_REGISTER_LIMIT => {
            after.clear_y(Y_REGISTER_LIMIT as u16);
        }
        FrameTransfer::Close { slots } if *slots as usize <= Y_REGISTER_LIMIT => {
            after.clear_y(Y_REGISTER_LIMIT as u16);
        }
        FrameTransfer::Open { .. }
        | FrameTransfer::Close { .. }
        | FrameTransfer::Trim { .. }
        | FrameTransfer::Restore(_)
        | FrameTransfer::ProofDependent { .. } => {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
    }
    for destination in action.transfer.term_definitions() {
        if !after.set(*destination, None) {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
    }
    match instruction {
        Instruction::Move { src, dst } => {
            if action.transfer.term_definitions().contains(dst)
                && !after.set(*dst, Some(role_for_operand(before, src)?))
            {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
        }
        Instruction::CallExt { .. } => {
            if !action.transfer.term_definitions().contains(&Register::X(0)) {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
            for destination in action.transfer.term_definitions() {
                if *destination != Register::X(0) {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
                if !after.set(*destination, Some(PreparedEffectLoopValue::EffectResult)) {
                    return Err(PreparedEffectLoopRejection::Unsupported);
                }
            }
        }
        Instruction::GcBif2 { a, b, dst, .. } => {
            let count_argument = count_argument.ok_or(PreparedEffectLoopRejection::Semantic)?;
            if role_for_operand(before, a)? != PreparedEffectLoopValue::Argument(count_argument)
                || role_for_operand(before, b)? != PreparedEffectLoopValue::Small(1)
            {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
            match action.transfer.term_definitions() {
                [] => {}
                [definition] if definition == dst => {
                    if !after.set(
                        *dst,
                        Some(PreparedEffectLoopValue::CounterMinusOne(count_argument)),
                    ) {
                        return Err(PreparedEffectLoopRejection::Unsupported);
                    }
                }
                _ => return Err(PreparedEffectLoopRejection::Unsupported),
            }
        }
        Instruction::Allocate { .. } | Instruction::Deallocate { .. } => {}
        Instruction::FuncInfo { .. }
        | Instruction::Label { .. }
        | Instruction::Line { .. }
        | Instruction::DebugLine { .. }
        | Instruction::IsEqExact { .. }
        | Instruction::IsInteger { .. }
        | Instruction::IsGe { .. }
        | Instruction::IsLt { .. }
        | Instruction::Jump { .. }
        | Instruction::Return => {
            if !action.transfer.term_definitions().is_empty() {
                return Err(PreparedEffectLoopRejection::Unsupported);
            }
        }
        Instruction::CallOnly { .. } => return Err(PreparedEffectLoopRejection::Unsupported),
        _ => return Err(PreparedEffectLoopRejection::Unsupported),
    }
    Ok(after)
}

fn propagate_register_roles(
    target: u32,
    state: PreparedEffectLoopRegisterState,
    sites: &[PreparedEffectLoopSite],
    states: &mut [Option<PreparedEffectLoopRegisterState>],
    pending: &mut VecDeque<u32>,
) -> Result<(), PreparedEffectLoopRejection> {
    let target_index =
        usize::try_from(target).map_err(|_| PreparedEffectLoopRejection::Semantic)?;
    let target_site = sites
        .get(target_index)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let state = restrict_initialized(state, target_site.initialized);
    let slot = states
        .get_mut(target_index)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    match slot {
        Some(existing) if *existing != state => Err(PreparedEffectLoopRejection::Unsupported),
        Some(_) => Ok(()),
        None => {
            *slot = Some(state);
            pending.push_back(target);
            Ok(())
        }
    }
}

fn restrict_initialized(
    mut state: PreparedEffectLoopRegisterState,
    initialized: InitializedIntegerWords,
) -> PreparedEffectLoopRegisterState {
    for index in 0..X_REGISTER_LIMIT {
        let register = Register::X(index as u16);
        if !initialized.contains(register) {
            state.set(register, None);
        }
    }
    for index in 0..Y_REGISTER_LIMIT {
        let register = Register::Y(index as u16);
        if !initialized.contains(register) {
            state.set(register, None);
        }
    }
    state
}

fn role_for_operand(
    state: &PreparedEffectLoopRegisterState,
    operand: &Operand,
) -> Result<PreparedEffectLoopValue, PreparedEffectLoopRejection> {
    match operand {
        Operand::Register(register) => state
            .value(*register)
            .ok_or(PreparedEffectLoopRejection::Initialization),
        Operand::Literal(value) => match **value {
            ModuleValue::Small(value) => Ok(PreparedEffectLoopValue::Small(value)),
            ModuleValue::Atom(atom) => Ok(PreparedEffectLoopValue::Atom(atom)),
            ModuleValue::Nil => Ok(PreparedEffectLoopValue::Nil),
            ModuleValue::Image(_) => Err(PreparedEffectLoopRejection::Unsupported),
        },
    }
}

fn validate_resource_root_recipe(
    sites: &[PreparedEffectLoopSite],
    shape: PreparedEffectLoopShape,
    tail_arguments: &[PreparedEffectLoopValue],
) -> Result<PreparedEffectLoopResourceRootRecipe, PreparedEffectLoopRejection> {
    let call = sites
        .get(shape.effect_call as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let PreparedEffectLoopValue::Argument(resource_argument) = call
        .registers_before
        .value(Register::X(0))
        .ok_or(PreparedEffectLoopRejection::Initialization)?
    else {
        return Err(PreparedEffectLoopRejection::Unsupported);
    };
    if resource_argument != shape.resource_argument {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let before_call_registers =
        root_register_mask(&call.registers_before, call.initialized, resource_argument);
    if before_call_registers == 0 {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let PreparedEffectLoopTarget::Site(successor_ordinal) = call
        .success
        .ok_or(PreparedEffectLoopRejection::Unsupported)?
    else {
        return Err(PreparedEffectLoopRejection::Unsupported);
    };
    let successor = sites
        .get(successor_ordinal as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let after_call_registers = root_register_mask(
        &successor.registers_before,
        successor.initialized,
        resource_argument,
    );
    if after_call_registers == 0 {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    let tail = sites
        .get(shape.backedge as usize)
        .ok_or(PreparedEffectLoopRejection::Semantic)?;
    let before_tail_registers =
        root_register_mask(&tail.registers_before, tail.initialized, resource_argument);
    if before_tail_registers == 0 {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    for site in sites
        .iter()
        .filter(|site| site.ordinal >= shape.effect_call && site.ordinal <= shape.backedge)
    {
        if !site
            .registers_before
            .resource_is_present(PreparedEffectLoopValue::Argument(resource_argument))
            || !register_state_has_initialized_root(site, resource_argument)
        {
            return Err(PreparedEffectLoopRejection::Unsupported);
        }
    }
    if tail_arguments.get(resource_argument as usize)
        != Some(&PreparedEffectLoopValue::Argument(resource_argument))
    {
        return Err(PreparedEffectLoopRejection::Unsupported);
    }
    Ok(PreparedEffectLoopResourceRootRecipe {
        argument: resource_argument,
        call_frame: call.pre_frame,
        before_call_registers,
        after_call_registers,
        after_call_frame: successor.pre_frame,
        before_tail_registers,
        tail_argument: resource_argument,
    })
}

fn root_register_mask(
    state: &PreparedEffectLoopRegisterState,
    initialized: InitializedIntegerWords,
    argument: u16,
) -> u32 {
    let wanted = PreparedEffectLoopValue::Argument(argument);
    let mut mask = 0u32;
    for index in 0..X_REGISTER_LIMIT {
        let register = Register::X(index as u16);
        if initialized.contains(register) && state.values[index] == Some(wanted) {
            mask |= 1u32 << index;
        }
    }
    for index in 0..Y_REGISTER_LIMIT {
        let register = Register::Y(index as u16);
        if initialized.contains(register) && state.values[X_REGISTER_LIMIT + index] == Some(wanted)
        {
            mask |= 1u32 << (X_REGISTER_LIMIT + index);
        }
    }
    mask
}

fn register_state_has_initialized_root(site: &PreparedEffectLoopSite, argument: u16) -> bool {
    root_register_mask(&site.registers_before, site.initialized, argument) != 0
}

fn prepared_effect_loop_fingerprint(
    execution: &CompilerExecutionIr,
    sites: &[PreparedEffectLoopSite],
    entry: u32,
    shape: PreparedEffectLoopShape,
    call_target: &PreparedEffectLoopCallTarget,
    tail_arguments: &[PreparedEffectLoopValue],
    module: &DreamModule,
) -> Result<[u8; 32], PreparedEffectLoopRejection> {
    let source_fingerprint = term_control_execution_fingerprint(execution)
        .map_err(|_| PreparedEffectLoopRejection::Semantic)?;
    let mut hasher = Sha256::new();
    hasher.update(b"DREAM.prepared-effect-loop.source.v1\0");
    hasher.update(source_fingerprint);
    hasher.update(entry.to_le_bytes());
    for value in [
        shape.entry_guard,
        shape.loop_entry,
        shape.allocate,
        shape.effect_call,
        shape.small_decrement,
        shape.deallocate,
        shape.backedge,
        shape.base_return,
        u32::from(shape.count_argument),
        u32::from(shape.resource_argument),
        shape.arity,
        u32::from(shape.frame_slots),
    ] {
        hasher.update(value.to_le_bytes());
    }
    hasher.update(call_target.module.as_bytes());
    hasher.update([0]);
    hasher.update(call_target.function.as_bytes());
    hasher.update(call_target.arity.to_le_bytes());
    for site in sites {
        hasher.update(site.source.offset.index().to_le_bytes());
        hasher.update(site.ordinal.to_le_bytes());
        hasher.update([operation_tag(site.operation)]);
        hash_target(&mut hasher, site.success);
        hash_target(&mut hasher, site.failure);
        for value in site.registers_before.values {
            hash_value(&mut hasher, value, module);
        }
    }
    for value in tail_arguments {
        hash_value(&mut hasher, Some(*value), module);
    }
    Ok(hasher.finalize().into())
}

fn operation_tag(operation: PreparedEffectLoopOperation) -> u8 {
    match operation {
        PreparedEffectLoopOperation::Marker => 0,
        PreparedEffectLoopOperation::Move => 1,
        PreparedEffectLoopOperation::Guard(PreparedEffectLoopGuard::IsEqExact) => 2,
        PreparedEffectLoopOperation::Guard(PreparedEffectLoopGuard::IsInteger) => 3,
        PreparedEffectLoopOperation::Guard(PreparedEffectLoopGuard::IsGe) => 4,
        PreparedEffectLoopOperation::Guard(PreparedEffectLoopGuard::IsLt) => 5,
        PreparedEffectLoopOperation::Allocate => 6,
        PreparedEffectLoopOperation::CallExt => 7,
        PreparedEffectLoopOperation::SmallSubtract => 8,
        PreparedEffectLoopOperation::Deallocate => 9,
        PreparedEffectLoopOperation::CallOnly => 10,
        PreparedEffectLoopOperation::Return => 11,
        PreparedEffectLoopOperation::Jump => 12,
    }
}

fn hash_target(hasher: &mut Sha256, target: Option<PreparedEffectLoopTarget>) {
    match target {
        None => hasher.update([0]),
        Some(PreparedEffectLoopTarget::OriginalExit) => hasher.update([1]),
        Some(PreparedEffectLoopTarget::Site(ordinal)) => {
            hasher.update([2]);
            hasher.update(ordinal.to_le_bytes());
        }
    }
}

fn hash_value(hasher: &mut Sha256, value: Option<PreparedEffectLoopValue>, module: &DreamModule) {
    match value {
        None => hasher.update([0]),
        Some(PreparedEffectLoopValue::Argument(index)) => {
            hasher.update([1]);
            hasher.update(index.to_le_bytes());
        }
        Some(PreparedEffectLoopValue::Small(value)) => {
            hasher.update([2]);
            hasher.update(value.to_le_bytes());
        }
        Some(PreparedEffectLoopValue::Atom(index)) => {
            hasher.update([3]);
            if let Some(atom) = module.atom(index) {
                hasher.update((atom.as_str().len() as u64).to_le_bytes());
                hasher.update(atom.as_str().as_bytes());
            } else {
                hasher.update(u64::MAX.to_le_bytes());
            }
        }
        Some(PreparedEffectLoopValue::Nil) => hasher.update([4]),
        Some(PreparedEffectLoopValue::EffectResult) => hasher.update([5]),
        Some(PreparedEffectLoopValue::CounterMinusOne(index)) => {
            hasher.update([6]);
            hasher.update(index.to_le_bytes());
        }
    }
}
