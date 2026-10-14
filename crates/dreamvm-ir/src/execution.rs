//! Preliminary compiler execution IR projected from semantic function facts.

use std::ops::Range;

use erly_symbols::Mfa;
use thiserror::Error;

use crate::{
    DreamModule, ExecutionAction, FReg, FunctionFacts, FunctionIr, FunctionSourceIdentity,
    Instruction, InstructionOffset, InstructionReachability, InstructionSite, InstructionSource,
    InstructionSubsite, InstructionSubsiteFacts, Label, ModuleSemanticIdentity, Register,
    SemanticEffect, StatepointReason, StatepointRoots, UnresolvedOutcomeProof,
};

/// Owned, backend-neutral compiler view of one lowered function.
///
/// The view deliberately does not copy [`crate::Instruction`] values. Each
/// [`ExecutionInstruction`] points back into the matching [`crate::DreamModule`]
/// source through its exact [`InstructionSource`]. The interpreter's typed
/// instruction stream remains the authority for opcode semantics and
/// storage-owning, VM-local operands. [`CompilerExecutionIr::bind`] validates
/// and borrows that authority when a compiler needs to resolve an instruction.
///
/// This is a preliminary AOT/JIT planning seam, not a native ABI. It names
/// logical registers, semantic effects, control actions, and statepoint inputs,
/// but no term representation, root slot, stack map, spill location, helper
/// convention, or resume record.
///
/// This view is source-stable and may be shared across independent loads of
/// identical raw BEAM. It contains canonical call identities, not packed atom
/// indices or VM-registry-local BIF references. Its source identity must never
/// key executable material: a VM-local binding and its code-lifetime authority
/// are separate concerns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompilerExecutionIr {
    /// Source-stable function identity.
    pub source: FunctionSourceIdentity,
    /// Canonical module, function, and arity identity.
    pub function: Mfa,
    range: Range<InstructionOffset>,
    instructions: Box<[ExecutionInstruction]>,
    unresolved_outcomes: Box<[UnresolvedOutcomeProof]>,
}

impl CompilerExecutionIr {
    /// Validate and borrow this semantic view with one VM-local module load.
    ///
    /// The returned value is the explicit compiler-facing path in this crate
    /// that resolves an [`InstructionSource`] into a storage-owning
    /// [`Instruction`].
    /// Its two lifetimes prevent either the module material or semantic view
    /// from being released while that resolution authority remains usable.
    ///
    /// A binding cannot escape the module borrow:
    ///
    /// ```compile_fail
    /// use dreamvm_ir::{CompilerExecutionBinding, CompilerExecutionIr, DreamModule};
    ///
    /// fn escape_module(
    ///     module: &DreamModule,
    ///     execution: &'static CompilerExecutionIr,
    /// ) -> CompilerExecutionBinding<'static, 'static> {
    ///     execution.bind(module).unwrap()
    /// }
    /// ```
    ///
    /// A binding cannot escape the semantic-view borrow:
    ///
    /// ```compile_fail
    /// use dreamvm_ir::{CompilerExecutionBinding, CompilerExecutionIr, DreamModule};
    ///
    /// fn escape_execution(
    ///     module: &'static DreamModule,
    ///     execution: &CompilerExecutionIr,
    /// ) -> CompilerExecutionBinding<'static, 'static> {
    ///     execution.bind(module).unwrap()
    /// }
    /// ```
    ///
    /// # Errors
    ///
    /// Returns [`CompilerExecutionBindingError`] when the view does not name
    /// the same semantic module, function, canonical instruction range, and
    /// instruction-source sequence as `module`.
    pub fn bind<'module, 'execution>(
        &'execution self,
        module: &'module DreamModule,
    ) -> Result<CompilerExecutionBinding<'module, 'execution>, CompilerExecutionBindingError> {
        let module_identity = module.semantic_identity();
        if self.source.module != module_identity {
            return Err(CompilerExecutionBindingError::ModuleIdentityMismatch {
                execution: self.source.module,
                module: module_identity,
            });
        }

        let function = module
            .functions
            .iter()
            .find(|function| function.entry == self.source.entry)
            .ok_or(CompilerExecutionBindingError::MissingFunction {
                entry: self.source.entry,
            })?;
        if &self.function.module != module.own_atom(module.name)
            || &self.function.function != module.own_atom(function.name)
            || self.function.arity != function.arity
        {
            return Err(CompilerExecutionBindingError::FunctionMismatch {
                execution: self.function.clone(),
                module: Mfa::new(
                    module.own_atom(module.name).clone(),
                    module.own_atom(function.name).clone(),
                    function.arity,
                ),
            });
        }

        let module_range = module.function_instruction_range(function).ok_or(
            CompilerExecutionBindingError::MissingFunction {
                entry: self.source.entry,
            },
        )?;
        let expected_range =
            InstructionOffset::new(module_range.start)..InstructionOffset::new(module_range.end);
        if self.range != expected_range || self.instructions.len() != module_range.len() {
            return Err(CompilerExecutionBindingError::InstructionRangeMismatch {
                execution: self.range.clone(),
                module: expected_range,
            });
        }

        for (local, instruction) in self.instructions.iter().enumerate() {
            let expected = InstructionSource {
                function: self.source,
                offset: InstructionOffset::new(module_range.start + local),
            };
            if instruction.source.function != expected.function {
                return Err(CompilerExecutionBindingError::InstructionFunctionMismatch {
                    instruction: expected.offset,
                });
            }
            if instruction.source.offset != expected.offset {
                return Err(CompilerExecutionBindingError::InstructionOffsetMismatch {
                    expected: expected.offset,
                    actual: instruction.source.offset,
                });
            }
        }

        Ok(CompilerExecutionBinding {
            module,
            execution: self,
            function,
        })
    }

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

    /// Iterate reachable whole-instruction CFG actions in source and outcome
    /// order.
    ///
    /// Internal-subsite actions are intentionally excluded. Consumers obtain
    /// them through [`ExecutionInstruction::internal_subsites`] or the joined
    /// [`ExecutionInstruction::statepoint_facts`] projection.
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

/// Failure to pair source-stable compiler facts with VM-local module material.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CompilerExecutionBindingError {
    /// The semantic source identities differ.
    #[error("compiler execution module identity {execution:?} does not match {module:?}")]
    ModuleIdentityMismatch {
        /// Identity retained by the compiler facts.
        execution: ModuleSemanticIdentity,
        /// Identity retained by the candidate module.
        module: ModuleSemanticIdentity,
    },
    /// The source entry does not name a function in the candidate module.
    #[error("compiler execution entry label {entry:?} has no canonical function")]
    MissingFunction {
        /// Unresolved function entry.
        entry: Label,
    },
    /// The canonical MFA differs despite a matching source entry.
    #[error("compiler execution function {execution} does not match {module}")]
    FunctionMismatch {
        /// MFA retained by the compiler facts.
        execution: Mfa,
        /// MFA derived from the candidate module.
        module: Mfa,
    },
    /// The compiler view does not cover the candidate function exactly.
    #[error("compiler execution range {execution:?} does not match {module:?}")]
    InstructionRangeMismatch {
        /// Range retained by the compiler facts.
        execution: Range<InstructionOffset>,
        /// Canonical range derived from the candidate module.
        module: Range<InstructionOffset>,
    },
    /// One compiler node names a different owning function.
    #[error("compiler instruction at {instruction} names the wrong source function")]
    InstructionFunctionMismatch {
        /// Canonical position of the malformed compiler node.
        instruction: InstructionOffset,
    },
    /// One compiler node names a different instruction offset.
    #[error("compiler instruction offset {actual} does not match {expected}")]
    InstructionOffsetMismatch {
        /// Canonical offset required by the compiler node's position.
        expected: InstructionOffset,
        /// Offset retained by the compiler node.
        actual: InstructionOffset,
    },
}

/// Borrowed resolution authority for one semantic view and VM-local load.
///
/// This narrow seam deliberately does not own executable text, literals,
/// dispatch cells, or invalidation epochs. The later runtime `CodeBinding`
/// authority described by the architecture plan owns those resources. This
/// value only proves that a source-stable view can resolve typed instructions
/// from one live module without retaining VM-local values itself.
#[derive(Debug)]
pub struct CompilerExecutionBinding<'module, 'execution> {
    module: &'module DreamModule,
    execution: &'execution CompilerExecutionIr,
    function: &'module FunctionIr,
}

impl<'module, 'execution> CompilerExecutionBinding<'module, 'execution> {
    /// VM-local module material that supplies storage-owning operands.
    pub const fn module(&self) -> &'module DreamModule {
        self.module
    }

    /// Source-stable semantic compiler view.
    pub const fn execution(&self) -> &'execution CompilerExecutionIr {
        self.execution
    }

    /// Canonical function selected within the VM-local module.
    pub const fn function(&self) -> &'module FunctionIr {
        self.function
    }

    /// Resolve one exact source into this binding's VM-local instruction.
    pub fn resolve_instruction(&self, source: InstructionSource) -> Option<&'module Instruction> {
        if source.function != self.execution.source
            || !self.execution.range.contains(&source.offset)
        {
            return None;
        }
        self.module.instructions.get(source.offset.index())
    }

    /// Resolve the storage-owning instruction for one compiler node.
    pub fn resolve_node(&self, node: &ExecutionInstruction) -> Option<&'module Instruction> {
        self.resolve_instruction(node.source)
    }
}

/// One lowered instruction's owned compiler facts.
///
/// The source offset identifies the authoritative instruction to lower. The
/// remaining fields are a lossless projection of [`crate::InstructionFacts`]
/// plus its outgoing CFG actions and logical statepoints.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecutionInstruction {
    /// Exact instruction and source-stable function identity.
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
    internal_subsites: Box<[InstructionSubsiteFacts]>,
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

    /// Analyzer-owned facts for reachable internal statepoint subsites.
    pub fn internal_subsites(&self) -> &[InstructionSubsiteFacts] {
        &self.internal_subsites
    }

    /// Return exact structural state and actions at one statepoint site.
    ///
    /// Whole-instruction facts come from instruction reachability and the
    /// ordinary CFG. Internal facts are analyzer-owned and never inferred from
    /// the containing instruction's aggregate actions.
    pub fn statepoint_facts(
        &self,
        statepoint: &ExecutionStatepoint,
    ) -> Option<ExecutionStatepointFacts<'_>> {
        let site = statepoint.site();
        if site.source() != self.source {
            return None;
        }
        match site.subsite() {
            InstructionSubsite::Instruction => {
                let InstructionReachability::Reachable(pre_state) = self.reachability else {
                    return None;
                };
                if self.actions.iter().any(|action| action.source != site) {
                    return None;
                }
                Some(ExecutionStatepointFacts {
                    site,
                    pre_state,
                    actions: &self.actions,
                })
            }
            _ => self
                .internal_subsites
                .iter()
                .find(|facts| facts.site() == site)
                .filter(|facts| {
                    facts
                        .actions()
                        .iter()
                        .all(|action| action.source == facts.site())
                })
                .map(|facts| ExecutionStatepointFacts {
                    site,
                    pre_state: facts.pre_state(),
                    actions: facts.actions(),
                }),
        }
    }

    /// Whether this compiler node is reachable from the function entry.
    pub const fn is_reachable(&self) -> bool {
        !matches!(&self.reachability, InstructionReachability::Unreachable)
    }
}

/// Borrowed exact facts for one reachable compiler statepoint.
#[derive(Debug, Clone, Copy)]
pub struct ExecutionStatepointFacts<'facts> {
    site: InstructionSite,
    pre_state: crate::InstructionState,
    actions: &'facts [ExecutionAction],
}

impl<'facts> ExecutionStatepointFacts<'facts> {
    /// Return the exact semantic location.
    pub const fn site(self) -> InstructionSite {
        self.site
    }

    /// Return the structural state immediately before this site.
    pub const fn pre_state(self) -> crate::InstructionState {
        self.pre_state
    }

    /// Return every exact semantic outcome from this site.
    pub const fn actions(self) -> &'facts [ExecutionAction] {
        self.actions
    }
}

/// One logical compiler statepoint at an instruction or command subsite.
///
/// This value preserves the exact liveness input supplied by BEAM semantics.
/// It does not assign any logical value to a physical root location. Backends
/// must honor the root contract before selecting a storage or synchronization
/// strategy.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ExecutionStatepoint {
    /// Exact instruction and source-stable function identity.
    pub source: InstructionSource,
    /// Instruction-local statepoint site.
    pub subsite: InstructionSubsite,
    /// Semantic reason values must be available at this site.
    pub reason: StatepointReason,
    /// Authoritative root contract supplied by BEAM semantics.
    pub roots: StatepointRoots,
}

impl ExecutionStatepoint {
    /// Return the canonical exact instruction/subsite location.
    pub const fn site(&self) -> InstructionSite {
        InstructionSite::new(self.source, self.subsite)
    }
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
                source: InstructionSite::instruction(source),
                target: edge.target.map(|offset| {
                    InstructionSite::instruction(InstructionSource {
                        function: facts.source,
                        offset,
                    })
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
                        roots: input.roots.clone(),
                    })
                    .collect::<Vec<_>>()
                    .into_boxed_slice(),
                actions: actions.into_boxed_slice(),
                internal_subsites: instruction.internal_subsites().into(),
            })
            .collect::<Vec<_>>()
            .into_boxed_slice();

        Self {
            source: facts.source,
            function: facts.function.clone(),
            range,
            instructions,
            unresolved_outcomes: facts.unresolved_outcomes().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use dreamvm_term::BifRef;
    use erly_symbols::{Atom, Mfa};

    use super::*;
    use crate::{
        BeamSourceIdentity, CallTarget, ControlFlowEdgeKind, DreamModule, ExtFunc, FunctionIr,
        Instruction, Label, LabelOffsets, PortableModuleAtomImage, RawBeamSha256,
    };

    fn module_bound_to(bif: BifRef, module_index: u32, function_index: u32) -> DreamModule {
        let _ = (module_index, function_index);
        let module_atom = "compiler_binding".parse::<Atom>().unwrap();
        let function_atom = "entry".parse::<Atom>().unwrap();
        let atom_image =
            PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()]).unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let function_name = atom_image.locus_of(&function_atom).unwrap();
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let mut module = DreamModule::with_defaults(
            atom_image,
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

    fn resolved_bif(binding: &CompilerExecutionBinding<'_, '_>) -> BifRef {
        let source = binding.execution().instructions()[1].source;
        let instruction = binding
            .resolve_instruction(source)
            .expect("bound source resolves through its module");
        let Instruction::NifStartBifIntercept { bif, .. } = instruction else {
            panic!("bound instruction retains the VM-local BIF reference");
        };
        *bif
    }

    fn external_module_bound_to(
        bif: BifRef,
        module_index: u32,
        function_index: u32,
        target_module_index: u32,
        target_function_index: u32,
    ) -> DreamModule {
        let _ = (
            module_index,
            function_index,
            target_module_index,
            target_function_index,
        );
        let module_atom = "compiler_caller".parse::<Atom>().unwrap();
        let function_atom = "entry".parse::<Atom>().unwrap();
        let target_module_atom = "target_module".parse::<Atom>().unwrap();
        let target_function_atom = "target_function".parse::<Atom>().unwrap();
        let atom_image = PortableModuleAtomImage::new(vec![
            module_atom.clone(),
            function_atom.clone(),
            target_module_atom.clone(),
            target_function_atom.clone(),
        ])
        .unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let function_name = atom_image.locus_of(&function_atom).unwrap();
        let target_module = atom_image.locus_of(&target_module_atom).unwrap();
        let target_function = atom_image.locus_of(&target_function_atom).unwrap();
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        let mut module = DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 1,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::CallExtOnly {
                    arity: 1,
                    dest: ExtFunc::new(target_module, target_function, 1).with_bif_ref(bif),
                },
            ],
            labels,
        );
        module.metadata.source_identity =
            BeamSourceIdentity::RawBeam(RawBeamSha256::digest(b"same external-call raw BEAM"));
        module
    }

    #[test]
    fn source_stable_view_rebinds_to_each_vm_local_module() {
        let first_module = module_bound_to(BifRef::new(7), 3, 5);
        let second_module = module_bound_to(BifRef::new(41), 103, 205);
        assert_ne!(first_module.name, second_module.name);
        assert_ne!(
            first_module.functions[0].name,
            second_module.functions[0].name
        );

        let first = first_module
            .analyze_function(&first_module.functions[0])
            .expect("first binding analyzes")
            .compiler_execution_ir();
        let second = second_module
            .analyze_function(&second_module.functions[0])
            .expect("second binding analyzes")
            .compiler_execution_ir();

        assert_eq!(first.source, second.source);
        assert_eq!(first, second);
        assert_eq!(
            first.function,
            Mfa::new(
                "compiler_binding".parse().unwrap(),
                "entry".parse().unwrap(),
                0
            )
        );
        assert!(first.actions().any(|action| matches!(
            &action.kind,
            ControlFlowEdgeKind::TailTransfer {
                target: CallTarget::Bif { target },
            } if target == &first.function
        )));

        let first_binding = first.bind(&first_module).expect("first module binds");
        let rebound = first
            .bind(&second_module)
            .expect("equal raw source rebinds to the second module");
        assert_eq!(resolved_bif(&first_binding), BifRef::new(7));
        assert_eq!(resolved_bif(&rebound), BifRef::new(41));
        assert!(
            first_binding
                .resolve_instruction(second.instructions()[1].source)
                .is_some()
        );
    }

    #[test]
    fn static_call_mfa_is_stable_while_local_dispatch_binding_changes() {
        let first_module = external_module_bound_to(BifRef::new(7), 3, 5, 11, 13);
        let second_module = external_module_bound_to(BifRef::new(41), 103, 205, 211, 213);
        let first = first_module
            .analyze_function(&first_module.functions[0])
            .expect("first external call analyzes")
            .compiler_execution_ir();
        let second = second_module
            .analyze_function(&second_module.functions[0])
            .expect("second external call analyzes")
            .compiler_execution_ir();

        assert_eq!(first, second);
        assert!(first.actions().any(|action| matches!(
            &action.kind,
            ControlFlowEdgeKind::TailTransfer {
                target: CallTarget::External { target },
            } if target == &Mfa::new(
                "target_module".parse().unwrap(),
                "target_function".parse().unwrap(),
                1,
            )
        )));

        for (execution, module, expected) in [
            (&first, &first_module, BifRef::new(7)),
            (&first, &second_module, BifRef::new(41)),
        ] {
            let binding = execution.bind(module).expect("external module binds");
            let Instruction::CallExtOnly { dest, .. } = binding
                .resolve_node(&execution.instructions()[1])
                .expect("external call resolves")
            else {
                panic!("bound instruction retains its external target");
            };
            assert_eq!(dest.bif_ref(), Some(expected));
        }
    }

    #[test]
    fn binding_rejects_wrong_source_function_range_and_provenance() {
        let module = module_bound_to(BifRef::new(7), 3, 5);
        let execution = module
            .analyze_function(&module.functions[0])
            .expect("binding fixture analyzes")
            .compiler_execution_ir();

        let mut wrong_source = module_bound_to(BifRef::new(7), 3, 5);
        wrong_source.metadata.source_identity =
            BeamSourceIdentity::RawBeam(RawBeamSha256::digest(b"different raw BEAM"));
        assert!(matches!(
            execution.bind(&wrong_source),
            Err(CompilerExecutionBindingError::ModuleIdentityMismatch { .. })
        ));

        let mut first_synthetic = module_bound_to(BifRef::new(7), 3, 5);
        first_synthetic.metadata.source_identity = BeamSourceIdentity::Synthetic;
        let mut second_synthetic = module_bound_to(BifRef::new(41), 103, 205);
        second_synthetic.metadata.source_identity = BeamSourceIdentity::Synthetic;
        let synthetic_execution = first_synthetic
            .analyze_function(&first_synthetic.functions[0])
            .expect("synthetic binding fixture analyzes")
            .compiler_execution_ir();
        assert!(matches!(
            synthetic_execution.bind(&second_synthetic),
            Err(CompilerExecutionBindingError::ModuleIdentityMismatch { .. })
        ));

        let mut wrong_entry = execution.clone();
        wrong_entry.source.entry = Label(9);
        assert!(matches!(
            wrong_entry.bind(&module),
            Err(CompilerExecutionBindingError::MissingFunction { .. })
        ));

        let mut wrong_function = execution.clone();
        wrong_function.function.function = "other".parse().unwrap();
        assert!(matches!(
            wrong_function.bind(&module),
            Err(CompilerExecutionBindingError::FunctionMismatch { .. })
        ));

        let mut wrong_range = execution.clone();
        wrong_range.range.end = InstructionOffset::new(1);
        assert!(matches!(
            wrong_range.bind(&module),
            Err(CompilerExecutionBindingError::InstructionRangeMismatch { .. })
        ));

        let mut wrong_node_function = execution.clone();
        wrong_node_function.instructions[1].source.function.entry = Label(9);
        assert!(matches!(
            wrong_node_function.bind(&module),
            Err(CompilerExecutionBindingError::InstructionFunctionMismatch { .. })
        ));

        let mut wrong_source_sequence = execution.clone();
        wrong_source_sequence.instructions[1].source.offset = InstructionOffset::new(0);
        assert!(matches!(
            wrong_source_sequence.bind(&module),
            Err(CompilerExecutionBindingError::InstructionOffsetMismatch { .. })
        ));
    }

    #[test]
    fn statepoint_fact_join_rejects_a_disagreeing_action_source() {
        let module_atom = "site_join".parse::<Atom>().unwrap();
        let function_atom = "entry".parse::<Atom>().unwrap();
        let atom_image =
            PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()]).unwrap();
        let module_name = atom_image.locus_of(&module_atom).unwrap();
        let function_name = atom_image.locus_of(&function_atom).unwrap();
        let mut labels = LabelOffsets::new();
        labels.insert(Label(1), 0);
        labels.insert(Label(2), 6);
        let module = DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 0,
                entry: Label(1),
            }],
            vec![
                Instruction::Label { n: 1 },
                Instruction::Allocate {
                    stack_need: 1,
                    live: 0,
                },
                Instruction::Catch {
                    y: 0,
                    fail: Label(2),
                },
                Instruction::CatchEnd { y: 0 },
                Instruction::Deallocate { n: 1 },
                Instruction::Return,
                Instruction::Label { n: 2 },
                Instruction::Deallocate { n: 1 },
                Instruction::Return,
            ],
            labels,
        );
        let mut execution = module
            .analyze_function(&module.functions[0])
            .expect("valid catch_end instruction analyzes")
            .compiler_execution_ir();
        let statepoint = execution.instructions[3].statepoints()[0].clone();
        assert!(
            execution.instructions[3]
                .statepoint_facts(&statepoint)
                .is_none()
        );

        // Production analysis exposes no conditional catch_end site here because
        // nothing can raise between catch and catch_end. Inject a test-only semantic
        // fact to keep the exact action-source join itself covered.
        let site = statepoint.site();
        let InstructionReachability::Reachable(pre_state) = &execution.instructions[3].reachability
        else {
            panic!("catch_end is reachable");
        };
        let pre_state = *pre_state;
        let mut action = execution.instructions[3].actions[0].clone();
        action.source = site;
        action.target = Some(InstructionSite::instruction(
            execution.instructions[4].source,
        ));
        execution.instructions[3].internal_subsites =
            Box::from([InstructionSubsiteFacts::for_test(
                site,
                pre_state,
                Box::from([action]),
            )]);
        assert!(
            execution.instructions[3]
                .statepoint_facts(&statepoint)
                .is_some()
        );

        let wrong_source = InstructionSite::instruction(execution.instructions[0].source);
        execution.instructions[3].internal_subsites[0]
            .replace_first_action_source_for_test(wrong_source);
        assert!(
            execution.instructions[3]
                .statepoint_facts(&statepoint)
                .is_none(),
            "the projection/certification join must fail closed on source disagreement"
        );
    }
}
