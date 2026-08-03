//! Preliminary compiler execution IR projected from semantic function facts.

use std::ops::Range;

use crate::{
    ControlFlowEdgeKind, FReg, FunctionFacts, FunctionSourceIdentity, InstructionOffset,
    InstructionReachability, InstructionSource, InstructionSubsite, LogicalRegisterTransfer,
    Register, SemanticEffect, StatepointReason, UnresolvedOutcomeProof,
};

/// Owned, backend-neutral compiler view of one lowered function.
///
/// The view deliberately does not copy [`crate::Instruction`] values. Each
/// [`ExecutionInstruction`] points back into the matching [`crate::DreamModule`]
/// generation through its exact [`InstructionSource`]. The interpreter's typed
/// instruction stream therefore remains the authority for opcode semantics and
/// storage-owning operands.
///
/// This is a preliminary AOT/JIT planning seam, not a native ABI. It names
/// logical registers, semantic effects, control actions, and statepoint inputs,
/// but no term representation, root slot, stack map, spill location, helper
/// convention, or resume record.
///
/// The complete view is also not a persistent or cross-VM cache value. Its
/// exact call actions may contain a VM-registry-local [`dreamvm_term::BifRef`].
/// A consumer owns it with the analyzed module binding even when the raw BEAM
/// generation identity matches a module in another VM.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerExecutionIr {
    /// Exact function-generation identity.
    pub source: FunctionSourceIdentity,
    range: Range<InstructionOffset>,
    instructions: Box<[ExecutionInstruction]>,
    unresolved_outcomes: Box<[UnresolvedOutcomeProof]>,
}

impl CompilerExecutionIr {
    /// Canonical half-open module-global instruction range.
    pub fn instruction_range(&self) -> Range<InstructionOffset> {
        self.range.clone()
    }

    /// Compiler nodes for every instruction in the canonical range.
    ///
    /// Dead residual instructions remain present and carry explicit
    /// [`InstructionReachability::Unreachable`] state.
    pub fn instructions(&self) -> &[ExecutionInstruction] {
        &self.instructions
    }

    /// Iterate all reachable outcome actions in source and outcome order.
    pub fn actions(&self) -> impl Iterator<Item = &ExecutionAction> {
        self.instructions
            .iter()
            .flat_map(ExecutionInstruction::actions)
    }

    /// Iterate all logical statepoints in source and liveness-input order.
    pub fn statepoints(&self) -> impl Iterator<Item = &ExecutionStatepoint> {
        self.instructions
            .iter()
            .flat_map(ExecutionInstruction::statepoints)
    }

    /// Source-level outcome proofs still needed for complete structural state.
    pub fn unresolved_outcomes(&self) -> &[UnresolvedOutcomeProof] {
        &self.unresolved_outcomes
    }

    /// Find a compiler node by module-global instruction offset.
    pub fn instruction(&self, offset: InstructionOffset) -> Option<&ExecutionInstruction> {
        let local = offset.index().checked_sub(self.range.start.index())?;
        self.instructions.get(local)
    }
}

/// One lowered instruction's owned compiler facts.
///
/// The source offset identifies the authoritative instruction to lower. The
/// remaining fields are a lossless projection of [`crate::InstructionFacts`]
/// plus its outgoing CFG actions and logical statepoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionInstruction {
    /// Exact instruction and module-generation identity.
    pub source: InstructionSource,
    /// Reachability and exact pre-instruction structural state when known.
    pub reachability: InstructionReachability,
    term_uses: Box<[Register]>,
    term_definitions: Box<[Register]>,
    float_uses: Box<[FReg]>,
    float_definitions: Box<[FReg]>,
    effects: Box<[SemanticEffect]>,
    statepoints: Box<[ExecutionStatepoint]>,
    actions: Box<[ExecutionAction]>,
}

impl ExecutionInstruction {
    /// Exact logical term-register reads, preserving operand order and repeats.
    pub fn term_uses(&self) -> &[Register] {
        &self.term_uses
    }

    /// Exact logical term-register definitions across successful outcomes.
    pub fn term_definitions(&self) -> &[Register] {
        &self.term_definitions
    }

    /// Exact logical float-register reads.
    pub fn float_uses(&self) -> &[FReg] {
        &self.float_uses
    }

    /// Exact logical float-register definitions across successful outcomes.
    pub fn float_definitions(&self) -> &[FReg] {
        &self.float_definitions
    }

    /// Orthogonal semantic effects in their original execution order.
    ///
    /// Effects are retained exactly rather than collapsed into an admission or
    /// replay class. A compiler must not infer that an unlisted effect is pure.
    pub fn effects(&self) -> &[SemanticEffect] {
        &self.effects
    }

    /// Logical statepoint inputs for this instruction and its subsites.
    pub fn statepoints(&self) -> &[ExecutionStatepoint] {
        &self.statepoints
    }

    /// Reachable semantic outcomes in canonical CFG order.
    pub fn actions(&self) -> &[ExecutionAction] {
        &self.actions
    }

    /// Whether this compiler node is reachable from the function entry.
    pub const fn is_reachable(&self) -> bool {
        !matches!(&self.reachability, InstructionReachability::Unreachable)
    }
}

/// One possible semantic control action after a lowered instruction.
///
/// An action is an owned, source-attributed projection of one
/// [`crate::ControlFlowEdge`]. It states the exact logical outcome and register
/// transfer without choosing a machine branch, call convention, side-exit
/// encoding, or interpreter-resume ABI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionAction {
    /// Instruction whose outcome performs this action.
    pub source: InstructionSource,
    /// Function-local target, or `None` when the action exits the function.
    pub target: Option<InstructionSource>,
    /// Exact semantic outcome.
    pub kind: ControlFlowEdgeKind,
    /// Logical register and frame transfer on this outcome.
    pub transfer: LogicalRegisterTransfer,
}

/// One logical compiler statepoint at an instruction or command subsite.
///
/// This value preserves the exact liveness input supplied by BEAM semantics.
/// It does not claim that an X-register prefix is the complete live set, and it
/// does not assign any logical value to a physical root location. Backends must
/// combine this input with their own dataflow before selecting a storage or
/// synchronization strategy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ExecutionStatepoint {
    /// Exact instruction and module-generation identity.
    pub source: InstructionSource,
    /// Instruction-local statepoint site.
    pub subsite: InstructionSubsite,
    /// Semantic reason values must be available at this site.
    pub reason: StatepointReason,
    /// Exact BEAM X-register live prefix when the opcode carries one.
    ///
    /// `None` means the opcode provides no prefix. It does not mean that no
    /// terms are live.
    pub live_x_prefix: Option<u32>,
}

impl FunctionFacts {
    /// Project these semantic facts into the owned compiler execution view.
    ///
    /// The projection is lossless for sources, accesses, effects, liveness
    /// inputs, CFG actions, transfers, reachability, and unresolved proofs. It
    /// adds no opcode semantics or physical execution policy.
    pub fn compiler_execution_ir(&self) -> CompilerExecutionIr {
        CompilerExecutionIr::from(self)
    }
}

impl From<&FunctionFacts> for CompilerExecutionIr {
    fn from(facts: &FunctionFacts) -> Self {
        let range = facts.instruction_range();
        let mut actions_by_instruction: Vec<Vec<ExecutionAction>> = (0..facts.instructions().len())
            .map(|_| Vec::new())
            .collect();

        for edge in facts.edges() {
            let local = edge
                .source
                .index()
                .checked_sub(range.start.index())
                .filter(|local| *local < actions_by_instruction.len())
                .expect("FunctionFacts edge source must be inside its instruction range");
            let source = InstructionSource {
                function: facts.source,
                offset: edge.source,
            };
            actions_by_instruction[local].push(ExecutionAction {
                source,
                target: edge.target.map(|offset| InstructionSource {
                    function: facts.source,
                    offset,
                }),
                kind: edge.kind.clone(),
                transfer: edge.transfer.clone(),
            });
        }

        let instructions = facts
            .instructions()
            .iter()
            .zip(actions_by_instruction)
            .map(|(instruction, actions)| ExecutionInstruction {
                source: instruction.source,
                reachability: instruction.reachability.clone(),
                term_uses: instruction.term_uses().into(),
                term_definitions: instruction.term_definitions().into(),
                float_uses: instruction.float_uses().into(),
                float_definitions: instruction.float_definitions().into(),
                effects: instruction.effects().into(),
                statepoints: instruction
                    .liveness_inputs()
                    .iter()
                    .map(|input| ExecutionStatepoint {
                        source: instruction.source,
                        subsite: input.subsite,
                        reason: input.reason,
                        live_x_prefix: input.live_x_prefix,
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                actions: actions.into_boxed_slice(),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();

        Self {
            source: facts.source,
            range,
            instructions,
            unresolved_outcomes: facts.unresolved_outcomes().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::{AtomIndex, BifRef};
    use erly_symbols::Atom;

    use super::*;
    use crate::{
        BeamSourceIdentity, CallTarget, DreamModule, FunctionIr, Instruction, Label, LabelOffsets,
        RawBeamSha256,
    };

    fn module_bound_to(bif: BifRef) -> DreamModule {
        let module_name = AtomIndex::pack("compiler_binding".parse::<Atom>().unwrap(), 0, 0);
        let function_name = AtomIndex::pack("entry".parse::<Atom>().unwrap(), 1, 0);
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let mut module = DreamModule::with_defaults(
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::NifStartBifIntercept { bif, arity: 0 },
            ],
            labels,
        );
        module.metadata.source_identity =
            BeamSourceIdentity::RawBeam(RawBeamSha256::digest(b"same exact raw BEAM"));
        module
    }

    fn bound_bif(execution: &CompilerExecutionIr) -> BifRef {
        execution
            .actions()
            .find_map(|action| match &action.kind {
                ControlFlowEdgeKind::TailTransfer {
                    target: CallTarget::Bif { bif, .. },
                } => Some(*bif),
                _ => None,
            })
            .expect("intercept tail action retains its BIF binding")
    }

    #[test]
    fn raw_source_identity_does_not_erase_vm_local_bif_binding() {
        let first = module_bound_to(BifRef::new(7));
        let second = module_bound_to(BifRef::new(41));
        let first = first
            .analyze_function(&first.functions[0])
            .expect("first binding analyzes")
            .compiler_execution_ir();
        let second = second
            .analyze_function(&second.functions[0])
            .expect("second binding analyzes")
            .compiler_execution_ir();

        assert_eq!(first.source, second.source);
        assert_eq!(bound_bif(&first), BifRef::new(7));
        assert_eq!(bound_bif(&second), BifRef::new(41));
        assert_ne!(first, second);
    }
}
