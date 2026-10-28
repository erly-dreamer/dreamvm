//! Shared bounded initialization authority for the real integer recursion compiler.
use dreamvm_ir::{
    CompilerExecutionIr, DreamModule, FrameTransfer, FunctionFacts, FunctionIr, Instruction,
    InstructionOffset, InstructionSource, Operand, Register, XRegisterClobber,
};
use std::collections::VecDeque;
use thiserror::Error;

pub(crate) const REGISTER_LIMIT: usize = 128;
const INSTRUCTION_LIMIT: usize = 4096;
pub(crate) const WORK_LIMIT: usize = 1_000_000;

/// Why the actual CFG cannot prove the selected initialized term roles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum IntegerRecursionInitializationRejection {
    /// The actual instruction namespace, entry or CFG target is inconsistent.
    #[error("integer initialization requires exact semantic CFG facts")]
    Semantic,
    /// The bounded control storage could not be reserved.
    #[error("integer initialization control storage could not be reserved")]
    Storage,
    /// The initial integer instruction or frame-transfer shape is unsupported.
    #[error("integer initialization instruction or frame shape is unsupported")]
    UnsupportedInitialization,
    /// The explicit instruction, register or deterministic work bound is exhausted.
    #[error("integer initialization exceeds its proof bound")]
    ProofLimit,
}

/// Proven term roles at one exact pre-instruction CFG point.
/// Allocation's NonValue definitions never enter this immutable bank.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InitializedIntegerWords {
    x: [u64; 2],
    y: [u64; 2],
}

impl InitializedIntegerWords {
    pub(crate) fn banks(&self) -> ([u64; 2], [u64; 2]) {
        (self.x, self.y)
    }

    /// Whether this register is proven to contain a valid term on every incoming outcome.
    pub fn contains(&self, register: Register) -> bool {
        let (bank, index) = match register {
            Register::X(index) => (&self.x, usize::from(index)),
            Register::Y(index) => (&self.y, usize::from(index)),
        };
        index < REGISTER_LIMIT && bank[index / 64] & (1 << (index % 64)) != 0
    }

    /// Minimum logical X and Y extents covering all initialized registers.
    /// Empty banks require zero slots. These facts do not qualify live words.
    pub fn required_register_extents(&self) -> (usize, usize) {
        fn extent([low, high]: [u64; 2]) -> usize {
            if high == 0 {
                u64::BITS as usize - low.leading_zeros() as usize
            } else {
                2 * u64::BITS as usize - high.leading_zeros() as usize
            }
        }
        (extent(self.x), extent(self.y))
    }

    fn set(
        &mut self,
        register: Register,
        valid: bool,
    ) -> Result<(), IntegerRecursionInitializationRejection> {
        let (bank, index) = match register {
            Register::X(index) => (&mut self.x, usize::from(index)),
            Register::Y(index) => (&mut self.y, usize::from(index)),
        };
        if index >= REGISTER_LIMIT {
            return Err(IntegerRecursionInitializationRejection::ProofLimit);
        }
        let mask = 1 << (index % 64);
        if valid {
            bank[index / 64] |= mask;
        } else {
            bank[index / 64] &= !mask;
        }
        Ok(())
    }

    fn trimmed_y(
        self,
        words: u16,
        remaining: u16,
    ) -> Result<Self, IntegerRecursionInitializationRejection> {
        if words
            .checked_add(remaining)
            .is_none_or(|slots| usize::from(slots) > REGISTER_LIMIT)
        {
            return Err(IntegerRecursionInitializationRejection::ProofLimit);
        }
        let mut after = self;
        after.y = [0; 2];
        for index in 0..remaining {
            after.set(
                Register::Y(index),
                self.contains(Register::Y(index + words)),
            )?;
        }
        Ok(after)
    }

    fn intersection(self, other: Self) -> Self {
        Self {
            x: [self.x[0] & other.x[0], self.x[1] & other.x[1]],
            y: [self.y[0] & other.y[0], self.y[1] & other.y[1]],
        }
    }
}

/// Sealed initialization proof tied to one exact complete execution IR.
#[derive(Debug)]
pub struct IntegerRecursionInitialization {
    execution: CompilerExecutionIr,
    states: Vec<Option<InitializedIntegerWords>>,
}
impl IntegerRecursionInitialization {
    /// Exact semantic authority that owns this proof's source namespace.
    pub const fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }
    /// Resolve only an exact source from this proof's original member.
    pub fn at(&self, source: InstructionSource) -> Option<InitializedIntegerWords> {
        let node = self.execution.instruction(source.offset)?;
        if node.source != source {
            return None;
        }
        let local = source
            .offset
            .index()
            .checked_sub(self.execution.instruction_range().start.index())?;
        self.states.get(local).copied().flatten()
    }
    /// Immutable proven states in the execution IR's canonical node order.
    pub fn states(&self) -> &[Option<InitializedIntegerWords>] {
        &self.states
    }
}

/// Borrowed initialization proof tied to an existing execution IR and facts.
#[derive(Debug)]
pub(crate) struct BorrowedIntegerRecursionInitialization<'a> {
    execution: &'a CompilerExecutionIr,
    states: Vec<Option<InitializedIntegerWords>>,
}

impl<'a> BorrowedIntegerRecursionInitialization<'a> {
    /// Resolve only an exact source from this proof's original member.
    pub fn at(&self, source: InstructionSource) -> Option<InitializedIntegerWords> {
        let node = self.execution.instruction(source.offset)?;
        if node.source != source {
            return None;
        }
        let local = source
            .offset
            .index()
            .checked_sub(self.execution.instruction_range().start.index())?;
        self.states.get(local).copied().flatten()
    }
}

/// Prove real term initialization using the module's exact outcome transfers.
/// New Y frames are cleared even though Allocate declares syntactic definitions.
///
/// # Errors
/// Unsupported operations, malformed CFG and bounded storage/work refusal reject.
///
/// # Panics
/// Panics if a queued worklist node has no initialization state, indicating an
/// internal worklist invariant violation. Input rejection remains a typed error.
pub fn prove_integer_recursion_initialization(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<IntegerRecursionInitialization, IntegerRecursionInitializationRejection> {
    prove_initialization(module, function, false)
}

/// Prove initialized canonical terms for the closed tuple/map control draft.
/// This reuses the integer producer's exact CFG engine, not its runtime banks.
/// It grants neither root exclusion nor generated execution permission.
///
/// # Errors
/// Rejects unsupported instructions, malformed CFG or bounded storage refusal.
///
/// # Panics
/// Panics only if an internal queued worklist node lacks its admitted state.
#[cfg(test)]
pub(crate) fn prove_term_control_initialization(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<IntegerRecursionInitialization, IntegerRecursionInitializationRejection> {
    prove_initialization(module, function, true)
}

pub(crate) fn prove_term_control_initialization_with_facts<'a>(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
    execution: &'a CompilerExecutionIr,
) -> Result<BorrowedIntegerRecursionInitialization<'a>, IntegerRecursionInitializationRejection> {
    let canonical = module
        .functions
        .iter()
        .find(|candidate| {
            candidate.entry == function.entry
                && candidate.name == function.name
                && candidate.arity == function.arity
        })
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let states = prove_initialization_dataflow(
        module,
        canonical,
        facts,
        InitializationProfile::TermControl,
    )?;
    Ok(BorrowedIntegerRecursionInitialization { execution, states })
}

/// Prove transaction source initialization with the shared CFG transfer engine.
/// The fixed proof bank remains separate from the actual runtime register extents.
pub(crate) fn prove_transaction_initialization_with_facts<'a>(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
    execution: &'a CompilerExecutionIr,
) -> Result<BorrowedIntegerRecursionInitialization<'a>, IntegerRecursionInitializationRejection> {
    let canonical = module
        .functions
        .iter()
        .find(|candidate| {
            candidate.entry == function.entry
                && candidate.name == function.name
                && candidate.arity == function.arity
        })
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let states = prove_initialization_dataflow(
        module,
        canonical,
        facts,
        InitializationProfile::Transaction,
    )?;
    Ok(BorrowedIntegerRecursionInitialization { execution, states })
}

fn prove_initialization(
    module: &DreamModule,
    function: &FunctionIr,
    term_control: bool,
) -> Result<IntegerRecursionInitialization, IntegerRecursionInitializationRejection> {
    let canonical = module
        .functions
        .iter()
        .find(|candidate| {
            candidate.entry == function.entry
                && candidate.name == function.name
                && candidate.arity == function.arity
        })
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let facts = module
        .analyze_function(canonical)
        .map_err(|_| IntegerRecursionInitializationRejection::Semantic)?;
    let states = prove_initialization_dataflow(
        module,
        canonical,
        &facts,
        if term_control {
            InitializationProfile::TermControl
        } else {
            InitializationProfile::Integer
        },
    )?;
    Ok(IntegerRecursionInitialization {
        execution: facts.compiler_execution_ir(),
        states,
    })
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum InitializationProfile {
    Integer,
    TermControl,
    Transaction,
}

fn prove_initialization_dataflow(
    module: &DreamModule,
    function: &FunctionIr,
    facts: &FunctionFacts,
    profile: InitializationProfile,
) -> Result<Vec<Option<InitializedIntegerWords>>, IntegerRecursionInitializationRejection> {
    let range = facts.instruction_range();
    let start = range.start.index();
    let count = facts.instructions().len();
    if count > INSTRUCTION_LIMIT || function.arity as usize > REGISTER_LIMIT {
        return Err(IntegerRecursionInitializationRejection::ProofLimit);
    }
    let entry = module
        .label_offsets
        .get(&function.entry)
        .and_then(|offset| offset.checked_sub(start))
        .filter(|local| *local < count)
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let mut states = Vec::new();
    states
        .try_reserve_exact(count)
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    states.resize(count, None);
    let mut queue = VecDeque::new();
    queue
        .try_reserve(count)
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    let mut queued = Vec::new();
    queued
        .try_reserve_exact(count)
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    queued.resize(count, false);
    let mut initial = InitializedIntegerWords {
        x: [0; 2],
        y: [0; 2],
    };
    for index in 0..function.arity {
        initial.set(Register::X(index as u16), true)?;
    }
    states[entry] = Some(initial);
    queued[entry] = true;
    queue.push_back(entry);
    let mut work = 0usize;
    while let Some(local) = queue.pop_front() {
        queued[local] = false;
        let before = states[local].expect("only initialized worklist nodes are queued");
        let source = InstructionOffset::new(start + local);
        let opcode = &module.instructions[source.index()];
        if profile != InitializationProfile::Transaction
            && !(matches!(
                opcode,
                Instruction::Label { .. }
                    | Instruction::Line { .. }
                    | Instruction::DebugLine { .. }
                    | Instruction::FuncInfo { .. }
                    | Instruction::Move { .. }
                    | Instruction::Swap { .. }
                    | Instruction::Allocate { .. }
                    | Instruction::AllocateHeap { .. }
                    | Instruction::Deallocate { .. }
                    | Instruction::InitYregs { .. }
                    | Instruction::Call { .. }
                    | Instruction::CallOnly { .. }
                    | Instruction::CallExt { .. }
                    | Instruction::CallExtOnly { .. }
                    | Instruction::Return
                    | Instruction::IsInteger { .. }
                    | Instruction::IsEqExact { .. }
                    | Instruction::IsNeExact { .. }
                    | Instruction::IsGe { .. }
                    | Instruction::IsLt { .. }
                    | Instruction::GcBif2 { .. }
                    | Instruction::Bif2 { .. }
                    | Instruction::SelectVal { .. }
                    | Instruction::Jump { .. }
                    | Instruction::TestHeap { .. }
                    | Instruction::BsStartMatch3 { .. }
                    | Instruction::BsStartMatch4 { .. }
                    | Instruction::BsMatch { .. }
            ) || (profile != InitializationProfile::Integer
                && matches!(
                    opcode,
                    Instruction::Trim { .. }
                        | Instruction::IsMap { .. }
                        | Instruction::IsTuple { .. }
                        | Instruction::IsTaggedTuple { .. }
                        | Instruction::TestArity { .. }
                        | Instruction::GetTupleElement { .. }
                        | Instruction::GetMapElements { .. }
                        | Instruction::PutMapAssoc { .. }
                        | Instruction::PutMapExact { .. }
                        | Instruction::PutTuple { .. }
                        | Instruction::Bif0 { .. }
                        | Instruction::Send
                        | Instruction::LoopRec { .. }
                        | Instruction::LoopRecEnd { .. }
                        | Instruction::RemoveMessage
                        | Instruction::Wait { .. }
                        | Instruction::Badmatch { .. }
                )))
        {
            return Err(IntegerRecursionInitializationRejection::UnsupportedInitialization);
        }
        for edge in facts.edges() {
            work = work
                .checked_add(1)
                .filter(|work| *work <= WORK_LIMIT)
                .ok_or(IntegerRecursionInitializationRejection::ProofLimit)?;
            if edge.source != source {
                continue;
            }
            // The term clause product stops before this original tail call.
            // Its argument uses are checked against the incoming state by the
            // plan, but no callee or return initialization is inferred here.
            if profile == InitializationProfile::TermControl
                && matches!(opcode, Instruction::CallOnly { .. })
            {
                continue;
            }
            let Some(target) = edge.target else {
                continue;
            };
            let target_local = target
                .index()
                .checked_sub(start)
                .filter(|local| *local < count)
                .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
            let after = apply_initialization_transfer(
                before,
                opcode,
                &edge.transfer,
                facts
                    .instruction(source)
                    .and_then(|node| node.pre_state())
                    .copied(),
                profile,
            )?;
            let merged = states[target_local].map_or(after, |old: InitializedIntegerWords| {
                old.intersection(after)
            });
            if states[target_local] != Some(merged) {
                states[target_local] = Some(merged);
                if !queued[target_local] {
                    queue.push_back(target_local);
                    queued[target_local] = true;
                }
            }
        }
    }
    Ok(states)
}

/// Apply the same original edge transfer used by all initialization profiles.
fn apply_initialization_transfer(
    before: InitializedIntegerWords,
    opcode: &Instruction,
    transfer: &dreamvm_ir::LogicalRegisterTransfer,
    state: Option<dreamvm_ir::InstructionState>,
    profile: InitializationProfile,
) -> Result<InitializedIntegerWords, IntegerRecursionInitializationRejection> {
    let mut after = before;
    if let XRegisterClobber::From(first) = transfer.x_clobber {
        for index in first as usize..REGISTER_LIMIT {
            after.set(Register::X(index as u16), false)?;
        }
    }
    match &transfer.frame {
        FrameTransfer::Preserve => {}
        FrameTransfer::Open { slots } => {
            if usize::from(*slots) > REGISTER_LIMIT {
                return Err(IntegerRecursionInitializationRejection::ProofLimit);
            }
            after.y = [0; 2];
        }
        FrameTransfer::Close { .. } => after.y = [0; 2],
        FrameTransfer::Trim { words, remaining } if profile != InitializationProfile::Integer => {
            let slots = words
                .checked_add(*remaining)
                .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
            if state.map(|state| state.frame) != Some(dreamvm_ir::FrameState::Open { slots }) {
                return Err(IntegerRecursionInitializationRejection::Semantic);
            }
            after.y = before.trimmed_y(*words, *remaining)?.y;
        }
        FrameTransfer::Restore(restore) if profile == InitializationProfile::Transaction => {
            if usize::from(restore.restored_slots()) > REGISTER_LIMIT {
                return Err(IntegerRecursionInitializationRejection::ProofLimit);
            }
            after.y = [0; 2];
            for target in 0..restore.restored_slots() {
                let valid = restore
                    .source_y(target)
                    .is_some_and(|source| before.contains(Register::Y(source)));
                after.set(Register::Y(target), valid)?;
            }
        }
        _ => return Err(IntegerRecursionInitializationRejection::UnsupportedInitialization),
    }
    match opcode {
        Instruction::Allocate { .. }
        | Instruction::AllocateHeap { .. }
        | Instruction::Trim { .. } => {}
        Instruction::Move { src, dst } => {
            let valid = match src {
                Operand::Register(register) => before.contains(*register),
                Operand::Literal(_) => true,
            };
            after.set(*dst, valid)?;
        }
        Instruction::Swap { a, b } => {
            after.set(*a, before.contains(*b))?;
            after.set(*b, before.contains(*a))?;
        }
        _ => {
            for register in transfer.term_definitions() {
                // A normal CatchEnd preserves X0; its exceptional branch can
                // construct X0 but needs a separate conditional proof.
                if profile == InitializationProfile::Transaction
                    && matches!(opcode, Instruction::CatchEnd { .. })
                    && *register == Register::X(0)
                {
                    after.set(*register, before.contains(*register))?;
                } else {
                    after.set(*register, true)?;
                }
            }
        }
    }
    Ok(after)
}

/// Apply an exact transaction edge using the shared transfer authority.
pub(crate) fn apply_transaction_initialization_transfer(
    before: InitializedIntegerWords,
    opcode: &Instruction,
    transfer: &dreamvm_ir::LogicalRegisterTransfer,
    state: Option<dreamvm_ir::InstructionState>,
) -> Result<InitializedIntegerWords, IntegerRecursionInitializationRejection> {
    apply_initialization_transfer(
        before,
        opcode,
        transfer,
        state,
        InitializationProfile::Transaction,
    )
}

/// Follow one admitted CallReturn through the original nonexceptional CFG.
/// Exceptional and later call-return edges end this one invocation's proof.
pub(crate) fn prove_transaction_return_path(
    binding: &dreamvm_ir::CompilerExecutionBinding<'_, '_>,
    call: usize,
    before: InitializedIntegerWords,
    work_remaining: &mut usize,
    known: impl Fn(usize) -> bool,
) -> Result<(usize, Vec<Option<InitializedIntegerWords>>), IntegerRecursionInitializationRejection>
{
    use dreamvm_ir::{ControlFlowEdgeKind, InstructionReachability, InstructionSubsite};
    let execution = binding.execution();
    let nodes = execution.instructions();
    let start = execution.instruction_range().start.index();
    let call_node = nodes
        .get(call)
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    charge_return_path_work(work_remaining, call_node.actions().len() + 1)?;
    let instruction = binding
        .resolve_node(call_node)
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let mut returns = call_node
        .actions()
        .iter()
        .filter(|action| matches!(action.kind, ControlFlowEdgeKind::CallReturn { .. }));
    let action = returns
        .next()
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    if returns.next().is_some() {
        return Err(IntegerRecursionInitializationRejection::Semantic);
    }
    let target = action
        .target
        .filter(|target| {
            target.function() == execution.source
                && target.subsite() == InstructionSubsite::Instruction
        })
        .and_then(|target| target.offset().index().checked_sub(start))
        .filter(|target| *target < nodes.len())
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let state = match call_node.reachability {
        InstructionReachability::Reachable(state) => Some(state),
        _ => None,
    };
    charge_return_path_work(work_remaining, return_transfer_work(&action.transfer)?)?;
    let initial =
        apply_transaction_initialization_transfer(before, instruction, &action.transfer, state)?;
    // Reserve the state, queue and fingerprint scans before allocating their
    // full-function stocks. All call origins share the caller's remaining work.
    let scans = nodes
        .len()
        .checked_mul(3)
        .ok_or(IntegerRecursionInitializationRejection::ProofLimit)?;
    charge_return_path_work(work_remaining, scans)?;
    let mut states = Vec::new();
    states
        .try_reserve_exact(nodes.len())
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    states.resize(nodes.len(), None);
    let mut queued = Vec::new();
    queued
        .try_reserve_exact(nodes.len())
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    queued.resize(nodes.len(), false);
    let mut queue = VecDeque::new();
    queue
        .try_reserve(nodes.len())
        .map_err(|_| IntegerRecursionInitializationRejection::Storage)?;
    states[target] = Some(initial);
    queued[target] = true;
    queue.push_back(target);
    while let Some(local) = queue.pop_front() {
        queued[local] = false;
        let before = states[local].expect("queued return path has a state");
        let node = &nodes[local];
        charge_return_path_work(work_remaining, node.term_uses().len() + 1)?;
        if !known(local) {
            continue;
        }
        let state = match node.reachability {
            InstructionReachability::Reachable(state) => Some(state),
            _ => continue,
        };
        let opcode = binding
            .resolve_node(node)
            .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
        let reads_initialized = if matches!(opcode, Instruction::CatchEnd { .. }) {
            // Only the guarded normal branch is admitted. The helper must
            // check the actual caught-exception flag before mutation.
            before.contains(Register::X(0))
        } else {
            node.term_uses()
                .iter()
                .all(|register| before.contains(*register))
        };
        if !reads_initialized {
            continue;
        }
        for edge in node.actions() {
            charge_return_path_work(work_remaining, return_transfer_work(&edge.transfer)?)?;
            if matches!(
                edge.kind,
                ControlFlowEdgeKind::ExceptionToHandler { .. }
                    | ControlFlowEdgeKind::ExceptionEscape
                    | ControlFlowEdgeKind::CallReturn { .. }
                    | ControlFlowEdgeKind::TailTransfer { .. }
            ) {
                continue;
            }
            let Some(next) = edge
                .target
                .filter(|target| {
                    target.function() == execution.source
                        && target.subsite() == InstructionSubsite::Instruction
                })
                .and_then(|target| target.offset().index().checked_sub(start))
                .filter(|next| *next < nodes.len())
            else {
                continue;
            };
            let after =
                apply_transaction_initialization_transfer(before, opcode, &edge.transfer, state)?;
            let merged = states[next].map_or(after, |old: InitializedIntegerWords| {
                old.intersection(after)
            });
            if states[next] != Some(merged) {
                states[next] = Some(merged);
                if !queued[next] {
                    queued[next] = true;
                    queue.push_back(next);
                }
            }
        }
    }
    Ok((target, states))
}

fn charge_return_path_work(
    remaining: &mut usize,
    units: usize,
) -> Result<(), IntegerRecursionInitializationRejection> {
    match remaining.checked_sub(units) {
        Some(next) => {
            *remaining = next;
            Ok(())
        }
        None => {
            *remaining = 0;
            Err(IntegerRecursionInitializationRejection::ProofLimit)
        }
    }
}

fn return_transfer_work(
    transfer: &dreamvm_ir::LogicalRegisterTransfer,
) -> Result<usize, IntegerRecursionInitializationRejection> {
    let x = match transfer.x_clobber {
        XRegisterClobber::From(first) => REGISTER_LIMIT.saturating_sub(
            usize::try_from(first)
                .map_err(|_| IntegerRecursionInitializationRejection::ProofLimit)?,
        ),
        _ => 0,
    };
    let y = match &transfer.frame {
        FrameTransfer::Open { .. } | FrameTransfer::Close { .. } => 2,
        FrameTransfer::Trim { remaining, .. } => usize::from(*remaining),
        FrameTransfer::Restore(restore) => usize::from(restore.restored_slots()),
        _ => 0,
    };
    x.checked_add(y)
        .and_then(|units| units.checked_add(transfer.term_definitions().len()))
        .and_then(|units| units.checked_add(1))
        .ok_or(IntegerRecursionInitializationRejection::ProofLimit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initialized_extents_cover_sparse_bank_boundaries() {
        let empty = InitializedIntegerWords {
            x: [0; 2],
            y: [0; 2],
        };
        assert_eq!(empty.required_register_extents(), (0, 0));
        for index in [0u16, 63, 64, 127] {
            let mut words = empty;
            words.set(Register::X(index), true).unwrap();
            assert_eq!(
                words.required_register_extents(),
                (usize::from(index) + 1, 0)
            );
            let y = 127 - index;
            words.set(Register::Y(y), true).unwrap();
            assert_eq!(
                words.required_register_extents(),
                (usize::from(index) + 1, usize::from(y) + 1)
            );
            words.set(Register::X(index), false).unwrap();
            assert_eq!(words.required_register_extents(), (0, usize::from(y) + 1));
        }
    }

    #[test]
    fn trim_initialization_uses_original_slots_and_clears_discarded_bits() {
        let mut before = InitializedIntegerWords {
            x: [0; 2],
            y: [0; 2],
        };
        for register in [
            Register::X(0),
            Register::Y(0),
            Register::Y(2),
            Register::Y(3),
        ] {
            before.set(register, true).unwrap();
        }
        let after = before.trimmed_y(1, 3).unwrap();
        assert!(!after.contains(Register::Y(0)), "old Y1 is uninitialized");
        assert!(after.contains(Register::Y(1)));
        assert!(after.contains(Register::Y(2)));
        assert!(
            !after.contains(Register::Y(3)),
            "discarded extent is not a root"
        );
        assert!(after.contains(Register::X(0)));
        let again = after.trimmed_y(1, 2).unwrap();
        assert!(again.contains(Register::Y(0)));
        assert!(again.contains(Register::Y(1)));
        assert!(!again.contains(Register::Y(2)));
        assert!(before.trimmed_y(u16::MAX, 1).is_err());
        assert!(before.trimmed_y(128, 1).is_err());
    }

    #[test]
    fn real_callback_trim_has_original_frame_bounds_and_sealed_successor() {
        let bifs = dreamvm_bif_erlang::BifTable::new();
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "native_gen_server_transaction",
        ))
        .unwrap();
        let mut module = dreamvm_ir::lower(&repr, &bifs).unwrap();
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3 && module.atom(function.name).unwrap().as_str() == "handle_call"
            })
            .unwrap();
        let proof = prove_term_control_initialization(&module, function).unwrap();
        let plan = crate::prepare_term_control_plan(&module, function).unwrap();
        let mut trims = 0;
        for site in plan.sites() {
            let Instruction::Trim { words, remaining } =
                module.instructions[site.source.offset.index()]
            else {
                continue;
            };
            trims += 1;
            let crate::TermControlFlow::Operation {
                operation: crate::TermControlOperation::Trim,
                success: Some(next),
                failure: None,
            } = site.flow
            else {
                panic!("trim must keep its original successor")
            };
            let next = plan.sites()[next as usize].source;
            let before = proof.at(site.source).unwrap();
            let after = proof.at(next).unwrap();
            for index in 0..remaining {
                assert_eq!(
                    after.contains(Register::Y(index)),
                    before.contains(Register::Y(index + words))
                );
            }
            for index in remaining..128 {
                assert!(!after.contains(Register::Y(index)));
            }
        }
        assert!(
            trims > 0,
            "real compiler must exercise the original transfer"
        );
        assert!(
            prove_integer_recursion_initialization(&module, function).is_err(),
            "integer profile stays unchanged"
        );
        let trim = plan
            .sites()
            .iter()
            .find(|site| {
                matches!(
                    module.instructions[site.source.offset.index()],
                    Instruction::Trim { .. }
                )
            })
            .unwrap()
            .source
            .offset
            .index();
        module.instructions[trim] = Instruction::Trim {
            words: 127,
            remaining: 127,
        };
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.arity == 3 && module.atom(function.name).unwrap().as_str() == "handle_call"
            })
            .unwrap();
        assert!(
            crate::prepare_term_control_plan(&module, function).is_err(),
            "a mismatched original frame must refuse"
        );
    }
}
