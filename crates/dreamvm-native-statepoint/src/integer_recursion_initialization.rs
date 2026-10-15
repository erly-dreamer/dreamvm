//! Shared bounded initialization authority for the real integer recursion compiler.
use dreamvm_ir::{
    CompilerExecutionIr, DreamModule, FrameTransfer, FunctionIr, Instruction, InstructionOffset,
    InstructionSource, Operand, Register, XRegisterClobber,
};
use std::collections::VecDeque;
use thiserror::Error;

pub(crate) const REGISTER_LIMIT: usize = 128;
const INSTRUCTION_LIMIT: usize = 4096;
const WORK_LIMIT: usize = 1_000_000;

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
    /// Whether this register is proven to contain a valid term on every incoming outcome.
    pub fn contains(&self, register: Register) -> bool {
        let (bank, index) = match register {
            Register::X(index) => (&self.x, usize::from(index)),
            Register::Y(index) => (&self.y, usize::from(index)),
        };
        index < REGISTER_LIMIT && bank[index / 64] & (1 << (index % 64)) != 0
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
pub(crate) fn prove_term_control_initialization(
    module: &DreamModule,
    function: &FunctionIr,
) -> Result<IntegerRecursionInitialization, IntegerRecursionInitializationRejection> {
    prove_initialization(module, function, true)
}

fn prove_initialization(
    module: &DreamModule,
    function: &FunctionIr,
    term_control: bool,
) -> Result<IntegerRecursionInitialization, IntegerRecursionInitializationRejection> {
    let function = module
        .functions
        .iter()
        .find(|candidate| {
            candidate.entry == function.entry
                && candidate.name == function.name
                && candidate.arity == function.arity
        })
        .ok_or(IntegerRecursionInitializationRejection::Semantic)?;
    let facts = module
        .analyze_function(function)
        .map_err(|_| IntegerRecursionInitializationRejection::Semantic)?;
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
        if !(matches!(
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
        ) || (term_control
            && matches!(
                opcode,
                Instruction::IsMap { .. }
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
            if term_control && matches!(opcode, Instruction::CallOnly { .. }) {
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
            let mut after = before;
            if let XRegisterClobber::From(first) = edge.transfer.x_clobber {
                for index in first as usize..REGISTER_LIMIT {
                    after.set(Register::X(index as u16), false)?;
                }
            }
            match &edge.transfer.frame {
                FrameTransfer::Preserve => {}
                FrameTransfer::Open { slots } => {
                    if usize::from(*slots) > REGISTER_LIMIT {
                        return Err(IntegerRecursionInitializationRejection::ProofLimit);
                    }
                    after.y = [0; 2];
                }
                FrameTransfer::Close { .. } => after.y = [0; 2],
                _ => {
                    return Err(IntegerRecursionInitializationRejection::UnsupportedInitialization);
                }
            }
            match opcode {
                Instruction::Allocate { .. } | Instruction::AllocateHeap { .. } => {}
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
                    for register in edge.transfer.term_definitions() {
                        after.set(*register, true)?;
                    }
                }
            }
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
    Ok(IntegerRecursionInitialization {
        execution: facts.compiler_execution_ir(),
        states,
    })
}
