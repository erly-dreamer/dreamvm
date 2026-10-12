//! Source-derived plan for one complete borrowed native loop.
//!
//! The plan is a semantic proof input for a later compiler. It owns no term,
//! register pointer, frame address, runtime BIF handle, or invocation lease.

use dreamvm_ir::{
    BifResolver, CompilerExecutionIr, DreamModule, FrameState, FunctionIr, Instruction,
    InstructionReachability, InstructionSource, ModuleAtomIndex, ModuleValue, Operand, Register,
};

use crate::{
    InitializedIntegerWords, IntegerRecursionInitializationRejection,
    integer_recursion_before_instruction::term_control_execution_fingerprint,
    integer_recursion_initialization::prove_term_control_initialization,
};

/// Bounded source-plan rejection. Resource failure never yields a partial plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum BorrowedLoopRejection {
    /// The function, source binding, or CFG is inconsistent.
    #[error("borrowed-loop source or CFG is inconsistent")]
    Semantic,
    /// The reachable source is outside the selected closed loop grammar.
    #[error("borrowed-loop source is outside the closed loop grammar")]
    Unsupported,
    /// An input or alias is not proven initialized at its source.
    #[error("borrowed-loop register is not proven initialized")]
    Initialization,
    /// The decrement source does not resolve to canonical erlang:-/2.
    #[error("borrowed-loop decrement is not the canonical subtraction BIF")]
    BifIdentity,
    /// Bounded plan storage could not be reserved.
    #[error("borrowed-loop plan storage admission failed")]
    Storage,
}

/// Exact admitted guard family.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopGuard {
    /// Exact equality, with the source failure edge retained separately.
    ExactEquality = 0,
    /// Integer type guard.
    IsInteger = 1,
    /// Signed greater-than-or-equal guard.
    IsGreaterOrEqual = 2,
    /// Signed less-than guard.
    IsLessThan = 3,
}

/// Operand fact copied from the exact source instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopOperand {
    /// A canonical X or Y register.
    Register(Register),
    /// An exact portable immediate, nil, or atom literal.
    ///
    /// Image literals are represented by the IR but rejected by the borrowed
    /// loop producer because activating them can allocate at a loop boundary.
    Literal(ModuleValue),
    /// An operand form outside the accepted scalar source grammar.
    Other,
}

/// Canonical alias/value role at a source transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopValue {
    /// One unchanged original function argument.
    Argument(u16),
    /// The value of a non-counter argument carried by the current loop cycle.
    ///
    /// At the first cycle entry this resolves from the original function
    /// argument. After a completed effect, it resolves through the sealed
    /// tail transfer from the preceding cycle.
    LoopCarriedArgument(u16),
    /// The current Small loop counter.
    Counter,
    /// The checked result of subtracting one from the Small counter.
    CounterMinusOne,
    /// Result written by the one canonical CallExt boundary.
    EffectResult,
    /// An exact immediate or module literal.
    Literal(ModuleValue),
    /// The destination is not a proved value in this loop state.
    Unknown,
}

/// Bounded symbolic X/Y role state at one source boundary.
///
/// The state contains no term value or register address. X0 through X15 occupy
/// slots 0 through 15, followed by Y0 and Y1. Registers outside that closed
/// geometry read as [`BorrowedLoopValue::Unknown`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct BorrowedLoopRegisterState {
    values: [BorrowedLoopValue; 18],
}

impl BorrowedLoopRegisterState {
    const EMPTY: Self = Self {
        values: [BorrowedLoopValue::Unknown; 18],
    };

    /// Return the proved symbolic role of one canonical register.
    pub const fn value(self, register: Register) -> BorrowedLoopValue {
        let index = match register {
            Register::X(index) if index < 16 => index as usize,
            Register::Y(index) if index < 2 => 16 + index as usize,
            _ => return BorrowedLoopValue::Unknown,
        };
        self.values[index]
    }
}

/// Source-owned arithmetic BIF identity, independent of a VM-local BifRef.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopBif {
    /// The canonical static `erlang:-/2` BIF.
    ErlangSubtract = 0,
}

/// Exact local target for one source outcome.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopTarget {
    /// Another reachable site in this exact execution view.
    Site(u32),
    /// The original instruction transfers outside the admitted function plan.
    /// The runtime must materialize and resume the ordinary Dispatcher at the
    /// current source so it retains the original exception or clause result.
    OriginalExit,
}

/// Typed operation proved at one source site.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BorrowedLoopOperation {
    /// A zero-cost label or line marker.
    Marker,
    /// A source-proven register or literal move and its alias result.
    Move {
        /// Exact source operand.
        source: BorrowedLoopOperand,
        /// Exact destination register.
        destination: Register,
        /// Alias role after the move.
        value: BorrowedLoopValue,
    },
    /// One of the admitted Small-loop guards.
    Guard {
        /// Exact predicate family.
        predicate: BorrowedLoopGuard,
        /// First source operand.
        left: BorrowedLoopOperand,
        /// Second operand, absent only for `is_integer`.
        right: Option<BorrowedLoopOperand>,
    },
    /// Open the source's one or two Y slots.
    Allocate {
        /// Exact logical Y extent.
        slots: u16,
        /// X-register live count at the canonical allocation point.
        live: u16,
    },
    /// The one effect-capable canonical external call.
    CallExt {
        /// Exact source arity.
        arity: u32,
        /// Exact source module atom locus.
        module: ModuleAtomIndex,
        /// Exact source function atom locus.
        function: ModuleAtomIndex,
    },
    /// Checked Small `erlang:-/2` with literal one.
    SmallSubtract {
        /// Canonical BIF identity, not a local `BifRef`.
        bif: BorrowedLoopBif,
        /// Exact current counter register.
        left: Register,
        /// Exact source literal, constrained to one.
        right: BorrowedLoopOperand,
        /// Exact destination register.
        destination: Register,
        /// Live X extent declared by the GC-capable source opcode.
        live: u32,
    },
    /// Close the source's Y frame before the tail edge.
    Deallocate {
        /// Exact logical Y extent closed by this source.
        slots: u16,
    },
    /// Exact same-function tail call to the analyzed entry.
    CallOnly {
        /// Exact source arity.
        arity: u32,
        /// Exact source label operand.
        label: u32,
    },
    /// Return from the base case.
    Return,
}

/// Ordered source site with exact structural and register facts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowedLoopSite {
    /// Exact instruction identity in the original execution view.
    pub source: InstructionSource,
    /// Ordinal in [`BorrowedLoopPlan::sites`].
    pub ordinal: u32,
    /// Source-qualified operation and operand roles.
    pub operation: BorrowedLoopOperation,
    /// Successful source successor, if this operation has one.
    pub success: Option<BorrowedLoopTarget>,
    /// Exact source failure successor, if conditional.
    pub failure: Option<BorrowedLoopTarget>,
    /// Standard instruction reduction debit at this exact source.
    pub opcode_debit: u32,
    /// Slot-step debit for this source. Each original instruction is charged.
    pub slot_step_cost: u32,
    /// The original poll occurs before the source's operation effects.
    pub poll_before: bool,
    /// Logical frame before this source.
    pub pre_frame: FrameState,
    /// Logical frame after successful source completion.
    pub post_frame: FrameState,
    /// Must-initialized term registers at this source.
    pub initialized: InitializedIntegerWords,
    /// Symbolic role of each supported X/Y register before this source.
    pub registers_before: BorrowedLoopRegisterState,
}

/// Source ordinals of the complete validated loop cycle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorrowedLoopShape {
    /// Entry zero guard separating base return from the loop edge.
    pub entry_guard: u32,
    /// First source reached on the nonzero loop edge.
    pub loop_entry: u32,
    /// The unique frame allocation in the cycle.
    pub allocate: u32,
    /// The unique canonical external effect in the cycle.
    pub effect_call: u32,
    /// The unique checked Small subtraction in the cycle.
    pub small_decrement: u32,
    /// The source-atomic frame deallocation before the backedge.
    pub deallocate: u32,
    /// The unique source-atomic same-entry tail edge.
    pub backedge: u32,
    /// The base-case Return source.
    pub base_return: u32,
    /// Function argument position carrying the loop counter.
    pub count_argument: u16,
    /// Exact reserved frame extent.
    pub frame_slots: u16,
    /// Exact function arity.
    pub arity: u32,
}

/// Complete semantic source plan for a closed borrowed loop.
pub struct BorrowedLoopPlan {
    execution: CompilerExecutionIr,
    sites: Vec<BorrowedLoopSite>,
    entry: u32,
    shape: BorrowedLoopShape,
    tail_arguments: Vec<BorrowedLoopValue>,
    fingerprint: [u8; 32],
}

impl BorrowedLoopPlan {
    /// Exact compiler execution authority retained by this plan.
    pub fn execution(&self) -> &CompilerExecutionIr {
        &self.execution
    }

    /// Original reachable instructions in source order.
    pub fn sites(&self) -> &[BorrowedLoopSite] {
        &self.sites
    }

    /// Exact shape sites for the one admitted cycle.
    pub const fn shape(&self) -> BorrowedLoopShape {
        self.shape
    }

    /// Entry source ordinal of the complete source plan.
    pub fn entry(&self) -> u32 {
        self.entry
    }

    /// Canonical source, operation, operand and edge commitment.
    pub const fn fingerprint(&self) -> &[u8; 32] {
        &self.fingerprint
    }

    /// Alias roles passed to the next same-function entry.
    ///
    /// Each entry is evaluated against the same completed cycle state before
    /// any next-cycle argument is installed. `LoopCarriedArgument(i)` reads
    /// the prior cycle's logical argument binding.
    pub fn tail_arguments(&self) -> &[BorrowedLoopValue] {
        &self.tail_arguments
    }

    /// Value role for an argument at the original function entry.
    pub fn entry_argument_role(&self, index: u16) -> Option<BorrowedLoopValue> {
        if u32::from(index) >= self.shape.arity {
            return None;
        }
        Some(if index == self.shape.count_argument {
            BorrowedLoopValue::Counter
        } else {
            BorrowedLoopValue::Argument(index)
        })
    }

    /// Sealed source role used to initialize one argument after the backedge.
    ///
    /// All returned roles are evaluated against the completed prior cycle
    /// before any next-cycle argument is installed.
    pub fn backedge_argument_role(&self, index: u16) -> Option<BorrowedLoopValue> {
        self.tail_arguments.get(usize::from(index)).copied()
    }

    /// Requested retained heap payload, including spare plan capacity.
    pub fn retained_heap_bytes(&self) -> Option<u64> {
        let sites = self
            .sites
            .capacity()
            .checked_mul(core::mem::size_of::<BorrowedLoopSite>())?;
        let tail = self
            .tail_arguments
            .capacity()
            .checked_mul(core::mem::size_of::<BorrowedLoopValue>())?;
        u64::try_from(sites.checked_add(tail)?).ok()?.checked_add(
            crate::integer_recursion_before_instruction::execution_retained_heap_bytes(
                &self.execution,
            )?,
        )
    }
}

/// Prove one source-derived Small loop with a canonical effect boundary.
///
/// The resolver is used only to prove that the GC-capable decrement is the
/// canonical static `erlang:-/2`; the VM-local handle is never retained.
///
/// # Errors
/// Returns a typed source, grammar, initialization, BIF, or storage refusal.
pub fn prepare_borrowed_loop_plan(
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &impl BifResolver,
) -> Result<BorrowedLoopPlan, BorrowedLoopRejection> {
    prepare_borrowed_loop_plan_inner(module, function, bifs)
}

fn prepare_borrowed_loop_plan_inner(
    module: &DreamModule,
    function: &FunctionIr,
    bifs: &impl BifResolver,
) -> Result<BorrowedLoopPlan, BorrowedLoopRejection> {
    let facts = module
        .analyze_function(function)
        .map_err(|_| BorrowedLoopRejection::Semantic)?;
    let execution = facts.compiler_execution_ir();
    let binding = execution
        .bind(module)
        .map_err(|_| BorrowedLoopRejection::Semantic)?;
    let initialization =
        prove_term_control_initialization(module, function).map_err(|error| match error {
            IntegerRecursionInitializationRejection::Storage => BorrowedLoopRejection::Storage,
            IntegerRecursionInitializationRejection::Semantic => BorrowedLoopRejection::Semantic,
            _ => BorrowedLoopRejection::Initialization,
        })?;
    if function.arity == 0 || function.arity > 16 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    if execution.instructions().len() > 128 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let entry_ip = *module
        .label_offsets
        .get(&function.entry)
        .ok_or(BorrowedLoopRejection::Semantic)?;
    let erlang = module
        .atom_image
        .iter()
        .find(|atom| atom.as_str() == "erlang")
        .ok_or(BorrowedLoopRejection::BifIdentity)?;
    let minus = module
        .atom_image
        .iter()
        .find(|atom| atom.as_str() == "-")
        .ok_or(BorrowedLoopRejection::BifIdentity)?;
    let subtract_bif = bifs
        .resolve_static_bif(erlang, minus, 2)
        .ok_or(BorrowedLoopRejection::BifIdentity)?;

    let mut sites = Vec::new();
    sites
        .try_reserve_exact(execution.instructions().len())
        .map_err(|_| BorrowedLoopRejection::Storage)?;
    for node in execution.instructions() {
        let state = match &node.reachability {
            InstructionReachability::Unreachable => continue,
            InstructionReachability::Reachable(state) => state,
            InstructionReachability::ProofDependent { .. } => {
                return Err(BorrowedLoopRejection::Unsupported);
            }
        };
        if state.active_handler.is_some() {
            return Err(BorrowedLoopRejection::Unsupported);
        }
        let initialized = initialization
            .at(node.source)
            .ok_or(BorrowedLoopRejection::Initialization)?;
        if node
            .term_uses()
            .iter()
            .any(|register| !initialized.contains(*register))
        {
            return Err(BorrowedLoopRejection::Initialization);
        }
        let instruction = binding
            .resolve_node(node)
            .ok_or(BorrowedLoopRejection::Semantic)?;
        let operation = match instruction {
            Instruction::Label { .. } | Instruction::Line { .. } => BorrowedLoopOperation::Marker,
            Instruction::Move { src, dst } => BorrowedLoopOperation::Move {
                source: loop_operand(src),
                destination: *dst,
                value: BorrowedLoopValue::Unknown,
            },
            Instruction::IsEqExact { a, b, .. } => BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::ExactEquality,
                left: loop_operand(a),
                right: Some(loop_operand(b)),
            },
            Instruction::IsInteger { src, .. } => BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::IsInteger,
                left: loop_operand(src),
                right: None,
            },
            Instruction::IsGe { a, b, .. } => BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::IsGreaterOrEqual,
                left: loop_operand(a),
                right: Some(loop_operand(b)),
            },
            Instruction::IsLt { a, b, .. } => BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::IsLessThan,
                left: loop_operand(a),
                right: Some(loop_operand(b)),
            },
            Instruction::Allocate { stack_need, live } if (1..=2).contains(stack_need) => {
                if state.frame != FrameState::NoFrame {
                    return Err(BorrowedLoopRejection::Unsupported);
                }
                BorrowedLoopOperation::Allocate {
                    slots: *stack_need,
                    live: *live,
                }
            }
            Instruction::CallExt { arity, dest } => BorrowedLoopOperation::CallExt {
                arity: *arity,
                module: dest.module,
                function: dest.function,
            },
            Instruction::GcBif2 {
                fail: _,
                live,
                bif,
                a: Operand::Register(left),
                b,
                dst,
            } if *bif == subtract_bif
                && matches!(b, Operand::Literal(value) if value.as_small() == Some(1)) =>
            {
                BorrowedLoopOperation::SmallSubtract {
                    bif: BorrowedLoopBif::ErlangSubtract,
                    left: *left,
                    right: loop_operand(b),
                    destination: *dst,
                    live: *live,
                }
            }
            Instruction::Deallocate { n } if (1..=2).contains(n) => {
                if state.frame != (FrameState::Open { slots: *n }) {
                    return Err(BorrowedLoopRejection::Unsupported);
                }
                BorrowedLoopOperation::Deallocate { slots: *n }
            }
            Instruction::CallOnly { arity, label } => BorrowedLoopOperation::CallOnly {
                arity: *arity,
                label: label.0,
            },
            Instruction::Return => BorrowedLoopOperation::Return,
            _ => return Err(BorrowedLoopRejection::Unsupported),
        };
        if operation_has_image_literal(operation) {
            return Err(BorrowedLoopRejection::Unsupported);
        }
        let ordinal = u32::try_from(sites.len()).map_err(|_| BorrowedLoopRejection::Storage)?;
        let pre_frame = state.frame;
        let post_frame = match operation {
            BorrowedLoopOperation::Allocate { slots, .. } => FrameState::Open { slots },
            BorrowedLoopOperation::Deallocate { .. } => FrameState::NoFrame,
            _ => pre_frame,
        };
        let mut success = None;
        let mut failure = None;
        for action in node.actions() {
            let target = action.target.map(|target| target.offset().index());
            let target = match target {
                Some(target) => Some(source_target(&execution, target)?),
                None => None,
            };
            match &action.kind {
                dreamvm_ir::ControlFlowEdgeKind::FallThrough
                | dreamvm_ir::ControlFlowEdgeKind::CallReturn { .. }
                | dreamvm_ir::ControlFlowEdgeKind::Resume {
                    kind: dreamvm_ir::ResumeKind::RuntimeCompletion,
                } => success = target,
                dreamvm_ir::ControlFlowEdgeKind::BranchFailure => failure = target,
                dreamvm_ir::ControlFlowEdgeKind::Return
                | dreamvm_ir::ControlFlowEdgeKind::ExceptionEscape
                | dreamvm_ir::ControlFlowEdgeKind::TailTransfer { .. } => {}
                dreamvm_ir::ControlFlowEdgeKind::Jump => success = target,
                _ => return Err(BorrowedLoopRejection::Unsupported),
            }
        }
        if let Instruction::CallOnly { label, .. } = instruction {
            let target_ip = *module
                .label_offsets
                .get(label)
                .ok_or(BorrowedLoopRejection::Semantic)?;
            success = Some(source_target(&execution, target_ip)?);
        }
        let opcode_debit = match instruction {
            Instruction::CallExt { .. } | Instruction::CallOnly { .. } | Instruction::Return => 1,
            _ => 0,
        };
        sites.push(BorrowedLoopSite {
            source: node.source,
            ordinal,
            operation,
            success,
            failure,
            opcode_debit,
            slot_step_cost: 1,
            poll_before: true,
            pre_frame,
            post_frame,
            initialized,
            registers_before: BorrowedLoopRegisterState::EMPTY,
        });
    }
    let entry = sites
        .iter()
        .position(|site| site.source.offset.index() == entry_ip)
        .and_then(|ordinal| u32::try_from(ordinal).ok())
        .ok_or(BorrowedLoopRejection::Semantic)?;
    let shape = prove_loop_shape(module, function, entry, &sites)?;
    let mut sites = sites;
    let tail_arguments = prove_register_roles(function, &mut sites, shape, entry)?;
    let fingerprint = borrowed_loop_fingerprint(&execution, &sites, shape, &tail_arguments)?;
    Ok(BorrowedLoopPlan {
        execution,
        sites,
        entry,
        shape,
        tail_arguments,
        fingerprint,
    })
}

fn loop_operand(operand: &Operand) -> BorrowedLoopOperand {
    match operand {
        Operand::Register(register) => BorrowedLoopOperand::Register(*register),
        Operand::Literal(value) => BorrowedLoopOperand::Literal(**value),
    }
}

fn operation_has_image_literal(operation: BorrowedLoopOperation) -> bool {
    let is_image = |operand| matches!(operand, BorrowedLoopOperand::Literal(ModuleValue::Image(_)));
    match operation {
        BorrowedLoopOperation::Move { source, .. } => is_image(source),
        BorrowedLoopOperation::Guard { left, right, .. } => {
            is_image(left) || right.is_some_and(is_image)
        }
        BorrowedLoopOperation::SmallSubtract { right, .. } => is_image(right),
        BorrowedLoopOperation::Marker
        | BorrowedLoopOperation::Allocate { .. }
        | BorrowedLoopOperation::CallExt { .. }
        | BorrowedLoopOperation::Deallocate { .. }
        | BorrowedLoopOperation::CallOnly { .. }
        | BorrowedLoopOperation::Return => false,
    }
}

fn source_target(
    execution: &CompilerExecutionIr,
    target_ip: usize,
) -> Result<BorrowedLoopTarget, BorrowedLoopRejection> {
    let source_offset = dreamvm_ir::InstructionOffset::new(target_ip);
    if !execution.instruction_range().contains(&source_offset) {
        return Ok(BorrowedLoopTarget::OriginalExit);
    }
    let Some((ordinal, _)) = execution
        .instructions()
        .iter()
        .filter(|candidate| {
            !matches!(
                &candidate.reachability,
                InstructionReachability::Unreachable
            )
        })
        .enumerate()
        .find(|(_, candidate)| candidate.source.offset.index() == target_ip)
    else {
        return Err(BorrowedLoopRejection::Unsupported);
    };
    u32::try_from(ordinal)
        .map(BorrowedLoopTarget::Site)
        .map_err(|_| BorrowedLoopRejection::Storage)
}

fn prove_loop_shape(
    module: &DreamModule,
    function: &FunctionIr,
    entry_ordinal: u32,
    sites: &[BorrowedLoopSite],
) -> Result<BorrowedLoopShape, BorrowedLoopRejection> {
    let backedges: Vec<_> = sites
        .iter()
        .filter_map(|site| match site.operation {
            BorrowedLoopOperation::CallOnly { arity, label }
                if arity == function.arity && label == function.entry.0 =>
            {
                Some(site.ordinal)
            }
            _ => None,
        })
        .collect();
    if backedges.len() != 1 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let backedge = backedges[0];
    let backedge_site = sites
        .get(backedge as usize)
        .ok_or(BorrowedLoopRejection::Semantic)?;
    let deallocate = backedge_site
        .source
        .offset
        .index()
        .checked_sub(1)
        .ok_or(BorrowedLoopRejection::Unsupported)?;
    if !module.is_source_atomic_tail_call_deallocation(deallocate) {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let deallocate_site = sites
        .iter()
        .find(|site| site.source.offset.index() == deallocate)
        .ok_or(BorrowedLoopRejection::Unsupported)?;
    let frame_slots = match deallocate_site.operation {
        BorrowedLoopOperation::Deallocate { slots } => slots,
        _ => return Err(BorrowedLoopRejection::Unsupported),
    };
    let entry_guard = sites
        .iter()
        .filter_map(|site| match site.operation {
            BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::ExactEquality,
                left: BorrowedLoopOperand::Register(Register::X(index)),
                right: Some(BorrowedLoopOperand::Literal(ModuleValue::Small(0))),
            }
            | BorrowedLoopOperation::Guard {
                predicate: BorrowedLoopGuard::ExactEquality,
                left: BorrowedLoopOperand::Literal(ModuleValue::Small(0)),
                right: Some(BorrowedLoopOperand::Register(Register::X(index))),
            } => Some((site.ordinal, index, site.success, site.failure)),
            _ => None,
        })
        .find_map(
            |(ordinal, index, success, failure)| match (success, failure) {
                (
                    Some(BorrowedLoopTarget::Site(success)),
                    Some(BorrowedLoopTarget::Site(failure)),
                ) if failure <= backedge && success > ordinal && success < failure => {
                    let base_has_return = sites
                        .iter()
                        .skip(success as usize)
                        .take(failure.saturating_sub(success) as usize)
                        .any(|site| matches!(site.operation, BorrowedLoopOperation::Return));
                    base_has_return.then_some((ordinal, index, failure, success))
                }
                _ => None,
            },
        )
        .ok_or(BorrowedLoopRejection::Unsupported)?;
    let (guard_ordinal, count_argument, loop_entry, base_start) = entry_guard;
    if u32::from(count_argument) >= function.arity
        || loop_entry <= guard_ordinal
        || base_start <= guard_ordinal
    {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let base_return = sites
        .iter()
        .skip(base_start as usize)
        .take(loop_entry.saturating_sub(base_start) as usize)
        .find(|site| matches!(site.operation, BorrowedLoopOperation::Return))
        .map(|site| site.ordinal)
        .ok_or(BorrowedLoopRejection::Unsupported)?;
    let in_cycle = |ordinal: u32| ordinal >= loop_entry && ordinal < backedge;
    let allocates: Vec<_> = sites
        .iter()
        .filter(|site| in_cycle(site.ordinal))
        .filter_map(|site| {
            matches!(site.operation, BorrowedLoopOperation::Allocate { .. }).then_some(site.ordinal)
        })
        .collect();
    let effects: Vec<_> = sites
        .iter()
        .filter(|site| in_cycle(site.ordinal))
        .filter_map(|site| {
            matches!(site.operation, BorrowedLoopOperation::CallExt { .. }).then_some(site.ordinal)
        })
        .collect();
    let subtracts: Vec<_> = sites
        .iter()
        .filter(|site| in_cycle(site.ordinal))
        .filter_map(|site| {
            matches!(site.operation, BorrowedLoopOperation::SmallSubtract { .. })
                .then_some(site.ordinal)
        })
        .collect();
    if allocates.len() != 1 || effects.len() != 1 || subtracts.len() != 1 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let allocate = allocates[0];
    let effect_call = effects[0];
    let small_decrement = subtracts[0];
    let Some(BorrowedLoopSite {
        operation: BorrowedLoopOperation::Allocate { slots, .. },
        ..
    }) = sites.get(allocate as usize)
    else {
        return Err(BorrowedLoopRejection::Semantic);
    };
    if *slots != frame_slots || frame_slots > 2 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    if !matches!(backedge_site.success, Some(BorrowedLoopTarget::Site(target)) if target == entry_ordinal)
    {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    if sites.iter().any(|site| site.ordinal > backedge) {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    for site in sites
        .iter()
        .filter(|site| site.ordinal >= loop_entry && site.ordinal < backedge)
    {
        if !matches!(site.success, Some(BorrowedLoopTarget::Site(next)) if next == site.ordinal + 1)
        {
            return Err(BorrowedLoopRejection::Unsupported);
        }
        if let Some(BorrowedLoopTarget::Site(failure)) = site.failure
            && failure >= loop_entry
            && failure <= backedge
        {
            return Err(BorrowedLoopRejection::Unsupported);
        }
    }
    Ok(BorrowedLoopShape {
        entry_guard: guard_ordinal,
        loop_entry,
        allocate,
        effect_call,
        small_decrement,
        deallocate: deallocate_site.ordinal,
        backedge,
        base_return,
        count_argument,
        frame_slots,
        arity: function.arity,
    })
}

fn prove_register_roles(
    function: &FunctionIr,
    sites: &mut [BorrowedLoopSite],
    shape: BorrowedLoopShape,
    entry: u32,
) -> Result<Vec<BorrowedLoopValue>, BorrowedLoopRejection> {
    let mut registers = BorrowedLoopRegisterState::EMPTY;
    for index in 0..function.arity {
        let role = if index == u32::from(shape.count_argument) {
            BorrowedLoopValue::Counter
        } else {
            BorrowedLoopValue::Argument(index as u16)
        };
        set_register_value(&mut registers, Register::X(index as u16), role)?;
    }

    let guard = sites
        .get(shape.entry_guard as usize)
        .ok_or(BorrowedLoopRejection::Semantic)?;
    let BorrowedLoopOperation::Guard { .. } = guard.operation else {
        return Err(BorrowedLoopRejection::Semantic);
    };
    let base_start = match guard.success {
        Some(BorrowedLoopTarget::Site(ordinal)) => ordinal,
        _ => return Err(BorrowedLoopRejection::Unsupported),
    };
    let loop_entry = shape.loop_entry;

    for site in sites
        .iter_mut()
        .skip(entry as usize)
        .take((shape.entry_guard + 1).saturating_sub(entry) as usize)
    {
        site.registers_before = registers;
        if site.ordinal != shape.entry_guard {
            if !matches!(site.operation, BorrowedLoopOperation::Marker) {
                return Err(BorrowedLoopRejection::Unsupported);
            }
            apply_loop_operation(site, &mut registers)?;
        }
    }

    for site in sites
        .iter_mut()
        .skip(base_start as usize)
        .take(shape.base_return.saturating_sub(base_start) as usize + 1)
    {
        site.registers_before = registers;
        apply_loop_operation(site, &mut registers)?;
    }

    registers = BorrowedLoopRegisterState::EMPTY;
    for index in 0..function.arity {
        let role = if index == u32::from(shape.count_argument) {
            BorrowedLoopValue::Counter
        } else {
            BorrowedLoopValue::LoopCarriedArgument(index as u16)
        };
        set_register_value(&mut registers, Register::X(index as u16), role)?;
    }
    for site in sites
        .iter_mut()
        .skip(loop_entry as usize)
        .take(shape.backedge.saturating_sub(loop_entry) as usize + 1)
    {
        site.registers_before = registers;
        apply_loop_operation(site, &mut registers)?;
    }
    let tail = sites
        .get(shape.backedge as usize)
        .ok_or(BorrowedLoopRejection::Semantic)?;
    let BorrowedLoopOperation::CallOnly { arity, .. } = tail.operation else {
        return Err(BorrowedLoopRejection::Semantic);
    };
    if arity != function.arity {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    let mut args = Vec::new();
    args.try_reserve_exact(arity as usize)
        .map_err(|_| BorrowedLoopRejection::Storage)?;
    for index in 0..arity {
        let value = registers.value(Register::X(index as u16));
        if index == u32::from(shape.count_argument) {
            if value != BorrowedLoopValue::CounterMinusOne {
                return Err(BorrowedLoopRejection::Unsupported);
            }
        } else {
            match value {
                BorrowedLoopValue::LoopCarriedArgument(source)
                    if u32::from(source) < shape.arity && source != shape.count_argument => {}
                BorrowedLoopValue::EffectResult => {}
                BorrowedLoopValue::Literal(
                    ModuleValue::Small(_) | ModuleValue::Atom(_) | ModuleValue::Nil,
                ) => {}
                // The selected runtime receipt carries the current counter,
                // but does not retain the pre-decrement value as an argument
                // binding. Refuse those transfers instead of deriving one.
                BorrowedLoopValue::Argument(_)
                | BorrowedLoopValue::LoopCarriedArgument(_)
                | BorrowedLoopValue::Counter
                | BorrowedLoopValue::CounterMinusOne
                | BorrowedLoopValue::Literal(ModuleValue::Image(_))
                | BorrowedLoopValue::Unknown => {
                    return Err(BorrowedLoopRejection::Unsupported);
                }
            }
        }
        args.push(value);
    }
    Ok(args)
}

fn register_index(register: Register) -> Result<usize, BorrowedLoopRejection> {
    let index = match register {
        Register::X(index) => usize::from(index),
        Register::Y(index) => 16usize
            .checked_add(usize::from(index))
            .ok_or(BorrowedLoopRejection::Storage)?,
    };
    if index >= 18 {
        return Err(BorrowedLoopRejection::Unsupported);
    }
    Ok(index)
}

fn set_register_value(
    values: &mut BorrowedLoopRegisterState,
    register: Register,
    value: BorrowedLoopValue,
) -> Result<(), BorrowedLoopRejection> {
    let index = register_index(register)?;
    values.values[index] = value;
    Ok(())
}

fn apply_loop_operation(
    site: &mut BorrowedLoopSite,
    registers: &mut BorrowedLoopRegisterState,
) -> Result<(), BorrowedLoopRejection> {
    match site.operation {
        BorrowedLoopOperation::Move {
            source,
            destination,
            ..
        } => {
            let value = match source {
                BorrowedLoopOperand::Register(register) => registers.value(register),
                BorrowedLoopOperand::Literal(value) => BorrowedLoopValue::Literal(value),
                BorrowedLoopOperand::Other => BorrowedLoopValue::Unknown,
            };
            if value == BorrowedLoopValue::Unknown {
                return Err(BorrowedLoopRejection::Unsupported);
            }
            set_register_value(registers, destination, value)?;
            site.operation = BorrowedLoopOperation::Move {
                source,
                destination,
                value,
            };
        }
        BorrowedLoopOperation::Allocate { slots, .. } => {
            for index in 0..slots {
                set_register_value(
                    registers,
                    Register::Y(index),
                    BorrowedLoopValue::Literal(ModuleValue::Nil),
                )?;
            }
        }
        BorrowedLoopOperation::CallExt { .. } => {
            set_register_value(registers, Register::X(0), BorrowedLoopValue::EffectResult)?;
        }
        BorrowedLoopOperation::SmallSubtract {
            left,
            right: BorrowedLoopOperand::Literal(ModuleValue::Small(1)),
            destination,
            ..
        } => {
            if registers.value(left) != BorrowedLoopValue::Counter {
                return Err(BorrowedLoopRejection::Unsupported);
            }
            set_register_value(registers, destination, BorrowedLoopValue::CounterMinusOne)?;
        }
        BorrowedLoopOperation::SmallSubtract { .. } => {
            return Err(BorrowedLoopRejection::Unsupported);
        }
        BorrowedLoopOperation::Deallocate { slots } => {
            for index in 0..slots {
                set_register_value(registers, Register::Y(index), BorrowedLoopValue::Unknown)?;
            }
        }
        BorrowedLoopOperation::Guard { .. }
        | BorrowedLoopOperation::Marker
        | BorrowedLoopOperation::CallOnly { .. }
        | BorrowedLoopOperation::Return => {}
    }
    Ok(())
}

fn borrowed_loop_fingerprint(
    execution: &CompilerExecutionIr,
    sites: &[BorrowedLoopSite],
    shape: BorrowedLoopShape,
    tail_arguments: &[BorrowedLoopValue],
) -> Result<[u8; 32], BorrowedLoopRejection> {
    use sha2::{Digest, Sha256};
    let execution_digest = term_control_execution_fingerprint(execution)
        .map_err(|_| BorrowedLoopRejection::Unsupported)?;
    let mut digest = Sha256::new();
    digest.update(b"DREAM.borrowed-loop.plan.v2\0");
    digest.update(execution_digest);
    for ordinal in [
        shape.entry_guard,
        shape.loop_entry,
        shape.allocate,
        shape.effect_call,
        shape.small_decrement,
        shape.deallocate,
        shape.backedge,
        shape.base_return,
        u32::from(shape.count_argument),
        u32::from(shape.frame_slots),
        shape.arity,
    ] {
        digest.update(ordinal.to_le_bytes());
    }
    digest.update((sites.len() as u64).to_le_bytes());
    for site in sites {
        digest.update((site.source.offset.index() as u64).to_le_bytes());
        digest.update(site.ordinal.to_le_bytes());
        digest.update(site.opcode_debit.to_le_bytes());
        digest.update(site.slot_step_cost.to_le_bytes());
        digest.update(u32::from(site.poll_before).to_le_bytes());
        digest.update(frame_tag(site.pre_frame).to_le_bytes());
        digest.update(frame_tag(site.post_frame).to_le_bytes());
        encode_operation(&mut digest, site.operation);
        encode_target(&mut digest, site.success);
        encode_target(&mut digest, site.failure);
        for register in (0..64).map(Register::X).chain((0..64).map(Register::Y)) {
            digest.update([u8::from(site.initialized.contains(register))]);
        }
        for value in site.registers_before.values {
            encode_value(&mut digest, value);
        }
    }
    digest.update((tail_arguments.len() as u64).to_le_bytes());
    for value in tail_arguments {
        encode_value(&mut digest, *value);
    }
    Ok(digest.finalize().into())
}

fn encode_operation(digest: &mut sha2::Sha256, operation: BorrowedLoopOperation) {
    use sha2::Digest;
    match operation {
        BorrowedLoopOperation::Marker => digest.update([0]),
        BorrowedLoopOperation::Move {
            source,
            destination,
            value,
        } => {
            digest.update([1]);
            encode_operand(digest, source);
            encode_register(digest, destination);
            encode_value(digest, value);
        }
        BorrowedLoopOperation::Guard {
            predicate,
            left,
            right,
        } => {
            digest.update([2, predicate as u8]);
            encode_operand(digest, left);
            if let Some(right) = right {
                digest.update([1]);
                encode_operand(digest, right);
            } else {
                digest.update([0]);
            }
        }
        BorrowedLoopOperation::Allocate { slots, live } => {
            digest.update([3]);
            digest.update(slots.to_le_bytes());
            digest.update(live.to_le_bytes());
        }
        BorrowedLoopOperation::CallExt {
            arity,
            module: _,
            function: _,
        } => {
            digest.update([4]);
            digest.update(arity.to_le_bytes());
        }
        BorrowedLoopOperation::SmallSubtract {
            bif,
            left,
            right,
            destination,
            live,
        } => {
            digest.update([5, bif as u8]);
            encode_register(digest, left);
            encode_operand(digest, right);
            encode_register(digest, destination);
            digest.update(live.to_le_bytes());
        }
        BorrowedLoopOperation::Deallocate { slots } => {
            digest.update([6]);
            digest.update(slots.to_le_bytes());
        }
        BorrowedLoopOperation::CallOnly { arity, label: _ } => {
            digest.update([7]);
            digest.update(arity.to_le_bytes());
        }
        BorrowedLoopOperation::Return => digest.update([8]),
    }
}

fn encode_operand(digest: &mut sha2::Sha256, operand: BorrowedLoopOperand) {
    use sha2::Digest;
    match operand {
        BorrowedLoopOperand::Register(register) => {
            digest.update([0]);
            encode_register(digest, register);
        }
        BorrowedLoopOperand::Literal(value) => {
            digest.update([1, module_value_tag(value)]);
        }
        BorrowedLoopOperand::Other => digest.update([2]),
    }
}

fn encode_register(digest: &mut sha2::Sha256, register: Register) {
    use sha2::Digest;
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

fn encode_value(digest: &mut sha2::Sha256, value: BorrowedLoopValue) {
    use sha2::Digest;
    match value {
        BorrowedLoopValue::Argument(index) => {
            digest.update([0]);
            digest.update(index.to_le_bytes());
        }
        BorrowedLoopValue::LoopCarriedArgument(index) => {
            digest.update([6]);
            digest.update(index.to_le_bytes());
        }
        BorrowedLoopValue::Counter => digest.update([1]),
        BorrowedLoopValue::CounterMinusOne => digest.update([2]),
        BorrowedLoopValue::EffectResult => digest.update([3]),
        BorrowedLoopValue::Literal(value) => digest.update([4, module_value_tag(value)]),
        BorrowedLoopValue::Unknown => digest.update([5]),
    }
}

fn module_value_tag(value: ModuleValue) -> u8 {
    match value {
        ModuleValue::Small(_) => 0,
        ModuleValue::Atom(_) => 1,
        ModuleValue::Nil => 2,
        ModuleValue::Image(_) => 3,
    }
}

fn encode_target(digest: &mut sha2::Sha256, target: Option<BorrowedLoopTarget>) {
    use sha2::Digest;
    match target {
        None => digest.update([0]),
        Some(BorrowedLoopTarget::Site(ordinal)) => {
            digest.update([1]);
            digest.update(ordinal.to_le_bytes());
        }
        Some(BorrowedLoopTarget::OriginalExit) => digest.update([2]),
    }
}

fn frame_tag(frame: FrameState) -> u32 {
    match frame {
        FrameState::NoFrame => 0,
        FrameState::Open { slots } => 1 + u32::from(slots),
    }
}
