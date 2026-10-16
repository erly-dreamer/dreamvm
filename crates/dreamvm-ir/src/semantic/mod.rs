//! Owned per-function semantic facts for compiler consumers.

mod collector_safety;

mod visitors;

mod transfers;

mod subsites;

mod types;

use std::collections::VecDeque;
use std::ops::Range;

use erly_symbols::Mfa;

use crate::{BsMatchCommand, DreamModule, FunctionIr, Instruction, Label, Register};

use collector_safety::{
    CollectorSafetyAnalysis, analyze_collector_safety, collector_safety_is_needed,
};
use subsites::internal_subsite_facts;
use transfers::{
    branch_fail_label, call_target, empty_transfer, exceptional_float_clobber,
    exceptional_x_clobber, failure_transfer, instruction_may_raise, runtime_completion_edge,
    success_transfer,
};
pub use types::{
    AnalysisError, BsMatchProofGap, BsMatchRemainingProof, CallTarget, ControlFlowEdge,
    ControlFlowEdgeKind, ExecutionAction, FloatRegisterClobber, FrameEffect, FrameRestore,
    FrameState, FrameTransfer, FunctionFacts, FunctionSourceIdentity, HandlerEffect, HandlerKind,
    HandlerState, HeapEffect, HeapValueKind, InstructionFacts, InstructionOffset,
    InstructionReachability, InstructionSite, InstructionSource, InstructionState,
    InstructionSubsite, InstructionSubsiteFacts, InternalSiteProofGap, LivenessInput,
    LogicalRegisterTransfer, MailboxEffect, ModuleSemanticIdentity, RaiseEffect,
    ReceiveMarkerEffect, ResumeKind, RuntimeCallKind, SemanticEffect, SemanticEffectKind,
    StatepointReason, StatepointRoots, UnresolvedOutcomeProof, XRegisterClobber,
};
use visitors::{TimeoutOutcomes, timeout_outcomes, whole_instruction_effect};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct OpenFrame {
    slots: u16,
    removed: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InternalFrameState {
    NoFrame,
    Open(OpenFrame),
}

impl InternalFrameState {
    fn public(self) -> FrameState {
        match self {
            Self::NoFrame => FrameState::NoFrame,
            Self::Open(frame) => FrameState::Open { slots: frame.slots },
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct InternalHandler {
    kind: HandlerKind,
    target: InstructionOffset,
    slot_coordinate: u32,
    restore_frame: OpenFrame,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StructuralState {
    frame: InternalFrameState,
    handlers: Vec<InternalHandler>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum PropagatedState {
    Complete(StructuralState),
    ProofDependent(UnresolvedOutcomeProof),
}

impl From<StructuralState> for PropagatedState {
    fn from(state: StructuralState) -> Self {
        Self::Complete(state)
    }
}

impl StructuralState {
    fn entry() -> Self {
        Self {
            frame: InternalFrameState::NoFrame,
            handlers: Vec::new(),
        }
    }

    fn public(&self) -> Result<InstructionState, AnalysisError> {
        let active_handler = self
            .handlers
            .last()
            .map(|handler| public_handler(*handler, self.frame))
            .transpose()?;
        Ok(InstructionState {
            frame: self.frame.public(),
            active_handler,
        })
    }
}

fn public_handler(
    handler: InternalHandler,
    frame: InternalFrameState,
) -> Result<HandlerState, AnalysisError> {
    let InternalFrameState::Open(frame) = frame else {
        return Err(AnalysisError::IndexOverflow);
    };
    let tag = handler
        .slot_coordinate
        .checked_sub(frame.removed)
        .and_then(|tag| u16::try_from(tag).ok())
        .filter(|tag| *tag < frame.slots)
        .ok_or(AnalysisError::IndexOverflow)?;
    Ok(HandlerState {
        kind: handler.kind,
        target: handler.target,
        tag,
        restore_frame: FrameState::Open {
            slots: handler.restore_frame.slots,
        },
    })
}

struct Outcome {
    edge: ControlFlowEdge,
    target_state: Option<PropagatedState>,
}

type InternalSubsiteAnalysis =
    Result<(Box<[InstructionSubsiteFacts]>, Vec<UnresolvedOutcomeProof>), AnalysisError>;

struct CompletedStructuralAnalysis {
    states: Vec<Option<PropagatedState>>,
    edges_by_source: Vec<Vec<ControlFlowEdge>>,
    traversal_order: Vec<usize>,
}

impl DreamModule {
    /// Analyze one function into an owned, outcome-specific semantic CFG.
    ///
    /// Only instructions reachable from the function entry are structurally
    /// validated. This is required for lowered tail-call fusion, which keeps
    /// length-preserving dead residual instructions after the fused transfer.
    ///
    /// # Errors
    ///
    /// Returns [`AnalysisError`] when the function has no canonical range or
    /// any reachable control-flow path violates BEAM frame, handler, register,
    /// target, or join invariants.
    pub fn analyze_function(&self, function: &FunctionIr) -> Result<FunctionFacts, AnalysisError> {
        self.analyze_function_with_internal_subsite_analyzer(function, internal_subsite_facts)
    }

    fn analyze_function_with_internal_subsite_analyzer<F>(
        &self,
        function: &FunctionIr,
        mut analyze_internal_subsites: F,
    ) -> Result<FunctionFacts, AnalysisError>
    where
        F: FnMut(
            &DreamModule,
            &Range<usize>,
            usize,
            &StructuralState,
            FunctionSourceIdentity,
            &CompletedStructuralAnalysis,
            Option<&CollectorSafetyAnalysis>,
        ) -> InternalSubsiteAnalysis,
    {
        let range = self.function_instruction_range(function).ok_or(
            AnalysisError::MissingFunctionRange {
                entry: function.entry,
            },
        )?;
        let function_mfa = Mfa::new(
            self.own_atom(self.name).clone(),
            self.own_atom(function.name).clone(),
            function.arity,
        );
        let source = FunctionSourceIdentity {
            module: self.semantic_identity(),
            entry: function.entry,
        };
        let mut instructions = Vec::with_capacity(range.len());
        for offset in range.clone() {
            let mut term_uses = Vec::new();
            self.instructions[offset]
                .visit_term_register_uses(&mut |register| term_uses.push(register));
            let mut term_definitions = Vec::new();
            self.instructions[offset]
                .visit_term_register_defs(&mut |register| term_definitions.push(register));
            let mut float_uses = Vec::new();
            self.instructions[offset]
                .visit_float_register_uses(&mut |register| float_uses.push(register));
            let mut float_definitions = Vec::new();
            self.instructions[offset]
                .visit_float_register_defs(&mut |register| float_definitions.push(register));
            let mut effects = Vec::new();
            self.instructions[offset]
                .visit_semantic_effects(self, &mut |effect| effects.push(effect));
            let mut liveness_inputs = Vec::new();
            self.instructions[offset]
                .visit_liveness_inputs(&mut |input| liveness_inputs.push(input));
            instructions.push(InstructionFacts {
                source: InstructionSource {
                    function: source,
                    offset: InstructionOffset::new(offset),
                },
                reachability: InstructionReachability::Unreachable,
                term_uses: term_uses.into_boxed_slice(),
                term_definitions: term_definitions.into_boxed_slice(),
                float_uses: float_uses.into_boxed_slice(),
                float_definitions: float_definitions.into_boxed_slice(),
                effects: effects.into_boxed_slice(),
                liveness_inputs: liveness_inputs.into_boxed_slice(),
                internal_subsites: Box::new([]),
            });
        }

        let mut states = vec![None; range.len()];
        let mut edges_by_source: Vec<Vec<ControlFlowEdge>> =
            (0..range.len()).map(|_| Vec::new()).collect();
        let mut queue = VecDeque::new();
        let Some(entry_state) = states.first_mut() else {
            return Err(AnalysisError::MissingFunctionRange {
                entry: function.entry,
            });
        };
        *entry_state = Some(PropagatedState::Complete(StructuralState::entry()));
        queue.push_back(0usize);
        let mut traversal_order = Vec::with_capacity(range.len());

        while let Some(local) = queue.pop_front() {
            traversal_order.push(local);
            let offset = range.start + local;
            let state = states
                .get(local)
                .and_then(Option::as_ref)
                .ok_or(AnalysisError::IndexOverflow)?;
            let outcomes = match state {
                PropagatedState::Complete(state) => {
                    instructions[local].reachability =
                        InstructionReachability::Reachable(state.public()?);
                    analyze_instruction(self, &range, offset, state, &function_mfa)?
                }
                PropagatedState::ProofDependent(proof) => {
                    instructions[local].reachability = InstructionReachability::ProofDependent {
                        proof: proof.clone(),
                    };
                    analyze_proof_dependent_instruction(self, offset, proof, &function_mfa)?
                }
            };
            if outcomes.iter().any(|outcome| {
                matches!(
                    outcome.edge.kind,
                    ControlFlowEdgeKind::ExceptionToHandler { .. }
                        | ControlFlowEdgeKind::ExceptionEscape
                )
            }) && !instructions[local]
                .effects
                .iter()
                .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(_)))
            {
                let mut effects = instructions[local].effects.to_vec();
                effects.push(whole_instruction_effect(SemanticEffectKind::Raise(
                    RaiseEffect::May,
                )));
                instructions[local].effects = effects.into_boxed_slice();
            }
            for outcome in outcomes {
                if let (Some(target), Some(target_state)) =
                    (outcome.edge.target, outcome.target_state)
                {
                    let target_local = target
                        .index()
                        .checked_sub(range.start)
                        .filter(|target| *target < range.len())
                        .ok_or(AnalysisError::IncompatibleJoin { target })?;
                    match &states[target_local] {
                        None => {
                            states[target_local] = Some(target_state);
                            queue.push_back(target_local);
                        }
                        Some(existing) if *existing == target_state => {}
                        Some(_) => {
                            return Err(AnalysisError::IncompatibleJoin { target });
                        }
                    }
                }
                edges_by_source[local].push(outcome.edge);
            }
        }

        let structural = CompletedStructuralAnalysis {
            states,
            edges_by_source,
            traversal_order,
        };
        let collector_safety = collector_safety_is_needed(self, &range, &structural)
            .then(|| analyze_collector_safety(self, &range, function, &structural))
            .transpose()?;
        let mut unresolved_outcomes = Vec::new();
        for &local in &structural.traversal_order {
            let state = structural
                .states
                .get(local)
                .and_then(Option::as_ref)
                .ok_or(AnalysisError::IndexOverflow)?;
            let PropagatedState::Complete(state) = state else {
                continue;
            };
            let offset = range.start + local;
            let (internal_subsites, unresolved) = analyze_internal_subsites(
                self,
                &range,
                offset,
                state,
                source,
                &structural,
                collector_safety.as_ref(),
            )?;
            instructions[local].internal_subsites = internal_subsites;
            // Each visited instruction contributes distinct command/subsite gaps.
            unresolved_outcomes.extend(unresolved);
        }

        let CompletedStructuralAnalysis {
            states,
            edges_by_source,
            traversal_order: _,
        } = structural;

        let edges = edges_by_source
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .into_boxed_slice();
        for state in states.into_iter().flatten() {
            let PropagatedState::ProofDependent(proof) = state else {
                continue;
            };
            if !unresolved_outcomes.contains(&proof) {
                unresolved_outcomes.push(proof);
            }
        }
        Ok(FunctionFacts {
            source,
            function: function_mfa,
            range: InstructionOffset::new(range.start)..InstructionOffset::new(range.end),
            instructions: instructions.into_boxed_slice(),
            edges,
            unresolved_outcomes: unresolved_outcomes.into_boxed_slice(),
        })
    }

    /// Analyze every function in definition order.
    ///
    /// # Errors
    ///
    /// Returns the first [`AnalysisError`] encountered in definition order.
    pub fn analyze_functions(&self) -> Result<Vec<FunctionFacts>, AnalysisError> {
        self.functions
            .iter()
            .map(|function| self.analyze_function(function))
            .collect()
    }
}

fn analyze_instruction(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: &Mfa,
) -> Result<Vec<Outcome>, AnalysisError> {
    let source = InstructionOffset::new(offset);
    let instruction = &module.instructions[offset];
    validate_term_registers(state.frame, source, |check| {
        instruction.visit_term_register_uses(&mut |register| check(register));
    })?;
    validate_call_target(module, instruction, source, function)?;
    if let Some(outcome) = atomic_tail_call_dependency(module, range, offset, state, function)? {
        return Ok(vec![outcome]);
    }
    let post_state = structural_transition(module, range, instruction, state, source)?;
    validate_term_registers(post_state.frame, source, |check| {
        instruction.visit_term_register_defs(&mut |register| check(register));
    })?;

    match instruction.flow() {
        crate::InstructionFlow::FallThrough => {
            let target = next_offset(range, source)?;
            let mut outcomes = Vec::with_capacity(2);
            let kind = if runtime_completion_edge(instruction) {
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::RuntimeCompletion,
                }
            } else {
                ControlFlowEdgeKind::FallThrough
            };
            outcomes.push(Outcome {
                edge: ControlFlowEdge {
                    source,
                    target: Some(target),
                    kind,
                    transfer: success_transfer(instruction),
                },
                target_state: Some(post_state.into()),
            });
            if instruction_may_raise(module, instruction) {
                outcomes.push(exception_outcome(instruction, source, state)?);
            }
            Ok(outcomes)
        }
        crate::InstructionFlow::Branch => {
            let target = next_offset(range, source)?;
            let success_kind = if runtime_completion_edge(instruction) {
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::RuntimeCompletion,
                }
            } else {
                ControlFlowEdgeKind::FallThrough
            };
            let mut outcomes = vec![Outcome {
                edge: ControlFlowEdge {
                    source,
                    target: Some(target),
                    kind: success_kind,
                    transfer: success_transfer(instruction),
                },
                target_state: Some(post_state.into()),
            }];
            let fail = branch_fail_label(instruction);
            if fail == Label::NO_FAIL {
                outcomes.push(exception_outcome(instruction, source, state)?);
            } else {
                outcomes.push(jump_outcome(
                    module,
                    range,
                    source,
                    fail,
                    ControlFlowEdgeKind::BranchFailure,
                    failure_transfer(instruction),
                    state.clone(),
                )?);
            }
            Ok(outcomes)
        }
        crate::InstructionFlow::Jump => analyze_jump(module, range, instruction, source, state),
        crate::InstructionFlow::Call => {
            let target = next_offset(range, source)?;
            let call_target = call_target(module, instruction, function);
            Ok(vec![
                Outcome {
                    edge: ControlFlowEdge {
                        source,
                        target: Some(target),
                        kind: ControlFlowEdgeKind::CallReturn {
                            target: call_target,
                        },
                        transfer: success_transfer(instruction),
                    },
                    target_state: Some(post_state.into()),
                },
                exception_outcome(instruction, source, state)?,
            ])
        }
        crate::InstructionFlow::TailCall => Ok(vec![Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::TailTransfer {
                    target: call_target(module, instruction, function),
                },
                transfer: success_transfer(instruction),
            },
            target_state: None,
        }]),
        crate::InstructionFlow::Return => Ok(vec![Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::Return,
                transfer: success_transfer(instruction),
            },
            target_state: None,
        }]),
        crate::InstructionFlow::Raise => Ok(vec![exception_outcome(instruction, source, state)?]),
        crate::InstructionFlow::Suspend => {
            analyze_suspend(module, range, instruction, source, state)
        }
    }
}

fn atomic_tail_call_dependency(
    module: &DreamModule,
    range: &Range<usize>,
    offset: usize,
    state: &StructuralState,
    function: &Mfa,
) -> Result<Option<Outcome>, AnalysisError> {
    let Some(site) = module.lowering_provenance.atomic_tail_call_at(offset) else {
        return Ok(None);
    };
    let source = InstructionOffset::new(offset);
    let Instruction::Deallocate { n } = &module.instructions[offset] else {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    };
    let tail_call = site.tail_call;
    if tail_call != offset.saturating_add(1) || !range.contains(&tail_call) {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    let tail_instruction = &module.instructions[tail_call];
    if !matches!(
        tail_instruction,
        Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. }
    ) {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    require_no_handlers(state, source)?;
    let frame = require_open_frame(state.frame, source)?;
    if frame.slots == *n {
        return Ok(None);
    }

    let proof = UnresolvedOutcomeProof::AtomicTailCallDeallocation {
        deallocate_instruction: source,
        tail_call_instruction: InstructionOffset::new(tail_call),
        deallocate_slots: *n,
        open_slots: frame.slots,
        target: call_target(module, tail_instruction, function),
    };
    let mut transfer = success_transfer(&module.instructions[offset]);
    transfer.frame = FrameTransfer::ProofDependent {
        proof: proof.clone(),
    };
    Ok(Some(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(InstructionOffset::new(tail_call)),
            kind: ControlFlowEdgeKind::FallThrough,
            transfer,
        },
        target_state: Some(PropagatedState::ProofDependent(proof)),
    }))
}

fn analyze_proof_dependent_instruction(
    module: &DreamModule,
    offset: usize,
    proof: &UnresolvedOutcomeProof,
    function: &Mfa,
) -> Result<Vec<Outcome>, AnalysisError> {
    let source = InstructionOffset::new(offset);
    let UnresolvedOutcomeProof::AtomicTailCallDeallocation {
        tail_call_instruction,
        target,
        ..
    } = proof
    else {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    };
    let instruction = &module.instructions[offset];
    validate_call_target(module, instruction, source, function)?;
    if *tail_call_instruction != source
        || !matches!(
            instruction,
            Instruction::CallOnly { .. } | Instruction::CallExtOnly { .. }
        )
        || call_target(module, instruction, function) != *target
    {
        return Err(AnalysisError::MalformedLoweringProvenance {
            instruction: source,
        });
    }
    let mut transfer = success_transfer(instruction);
    transfer.frame = FrameTransfer::ProofDependent {
        proof: proof.clone(),
    };
    Ok(vec![Outcome {
        edge: ControlFlowEdge {
            source,
            target: None,
            kind: ControlFlowEdgeKind::TailTransfer {
                target: target.clone(),
            },
            transfer,
        },
        target_state: None,
    }])
}

fn is_function_clause_prologue(module: &DreamModule, range: &Range<usize>, target: usize) -> bool {
    target < range.start
        && module.instructions[target..range.start]
            .iter()
            .any(|instruction| matches!(instruction, Instruction::FuncInfo { .. }))
        && module.instructions[target..range.start]
            .iter()
            .all(|instruction| {
                matches!(
                    instruction,
                    Instruction::Label { .. }
                        | Instruction::Line { .. }
                        | Instruction::DebugLine { .. }
                        | Instruction::FuncInfo { .. }
                )
            })
}

fn analyze_jump(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Vec<Outcome>, AnalysisError> {
    let mut outcomes = Vec::new();
    match instruction {
        Instruction::SelectVal { fail, cases, .. } => outcomes.extend(select_outcomes(
            module,
            range,
            source,
            cases.iter().map(|(_, label)| *label),
            *fail,
            state,
        )?),
        Instruction::SelectTupleArity { fail, cases, .. } => outcomes.extend(select_outcomes(
            module,
            range,
            source,
            cases.iter().map(|(_, label)| *label),
            *fail,
            state,
        )?),
        Instruction::Jump { label } => outcomes.push(jump_outcome(
            module,
            range,
            source,
            *label,
            ControlFlowEdgeKind::Jump,
            empty_transfer(),
            state.clone(),
        )?),
        Instruction::LoopRecEnd { start } => outcomes.push(local_outcome(
            module,
            range,
            source,
            *start,
            ControlFlowEdgeKind::Jump,
            empty_transfer(),
            state.clone(),
        )?),
        Instruction::BsMatch { fail, commands, .. }
            if commands
                .iter()
                .any(|command| matches!(command, BsMatchCommand::NeverMatches)) =>
        {
            if *fail == Label::NO_FAIL {
                outcomes.push(exception_outcome(instruction, source, state)?);
            } else {
                outcomes.push(jump_outcome(
                    module,
                    range,
                    source,
                    *fail,
                    ControlFlowEdgeKind::BranchFailure,
                    failure_transfer(instruction),
                    state.clone(),
                )?);
            }
        }
        _ => unreachable!("InstructionFlow::Jump must name a jump instruction"),
    }
    Ok(outcomes)
}

/// One `SelectCase` edge per case label, in order, then the `SelectDefault` edge.
fn select_outcomes(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    case_labels: impl Iterator<Item = Label>,
    fail: Label,
    state: &StructuralState,
) -> Result<Vec<Outcome>, AnalysisError> {
    let mut outcomes = Vec::new();
    for (index, label) in case_labels.enumerate() {
        let index = u32::try_from(index).map_err(|_| AnalysisError::IndexOverflow)?;
        outcomes.push(jump_outcome(
            module,
            range,
            source,
            label,
            ControlFlowEdgeKind::SelectCase { index },
            empty_transfer(),
            state.clone(),
        )?);
    }
    outcomes.push(jump_outcome(
        module,
        range,
        source,
        fail,
        ControlFlowEdgeKind::SelectDefault,
        empty_transfer(),
        state.clone(),
    )?);
    Ok(outcomes)
}

fn jump_outcome(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
    kind: ControlFlowEdgeKind,
    transfer: LogicalRegisterTransfer,
    target_state: StructuralState,
) -> Result<Outcome, AnalysisError> {
    let target =
        module
            .label_offsets
            .get(&label)
            .copied()
            .ok_or(AnalysisError::NonLocalControlTarget {
                instruction: source,
                label,
            })?;
    if range.contains(&target) {
        return Ok(Outcome {
            edge: ControlFlowEdge {
                source,
                target: Some(InstructionOffset::new(target)),
                kind,
                transfer,
            },
            target_state: Some(target_state.into()),
        });
    }
    if is_function_clause_prologue(module, range, target) {
        return exception_outcome_with_clobber(
            source,
            &target_state,
            transfer.x_clobber,
            transfer.float_clobber,
        );
    }
    Err(AnalysisError::NonLocalControlTarget {
        instruction: source,
        label,
    })
}

fn analyze_suspend(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Vec<Outcome>, AnalysisError> {
    let resume_transfer = LogicalRegisterTransfer {
        term_definitions: Box::new([]),
        float_definitions: Box::new([]),
        x_clobber: XRegisterClobber::From(0),
        float_clobber: FloatRegisterClobber::All,
        frame: FrameTransfer::Preserve,
    };
    match instruction {
        Instruction::Wait { start } => Ok(vec![local_outcome(
            module,
            range,
            source,
            *start,
            ControlFlowEdgeKind::Resume {
                kind: ResumeKind::Message,
            },
            resume_transfer,
            state.clone(),
        )?]),
        Instruction::WaitTimeout { start, timeout } => {
            let mut outcomes = vec![local_outcome(
                module,
                range,
                source,
                *start,
                ControlFlowEdgeKind::Resume {
                    kind: ResumeKind::Message,
                },
                resume_transfer.clone(),
                state.clone(),
            )?];
            match timeout_outcomes(Some(module), timeout) {
                TimeoutOutcomes::Message => {}
                TimeoutOutcomes::MessageAndTimeout => {
                    let target = next_offset(range, source)?;
                    outcomes.push(Outcome {
                        edge: ControlFlowEdge {
                            source,
                            target: Some(target),
                            kind: ControlFlowEdgeKind::Resume {
                                kind: ResumeKind::Timeout,
                            },
                            transfer: resume_transfer,
                        },
                        target_state: Some(state.clone().into()),
                    });
                }
                TimeoutOutcomes::MessageAndException => {
                    outcomes.push(exception_outcome_with_clobber(
                        source,
                        state,
                        XRegisterClobber::From(0),
                        FloatRegisterClobber::All,
                    )?);
                }
                TimeoutOutcomes::MessageTimeoutAndException => {
                    let target = next_offset(range, source)?;
                    outcomes.push(Outcome {
                        edge: ControlFlowEdge {
                            source,
                            target: Some(target),
                            kind: ControlFlowEdgeKind::Resume {
                                kind: ResumeKind::Timeout,
                            },
                            transfer: resume_transfer,
                        },
                        target_state: Some(state.clone().into()),
                    });
                    outcomes.push(exception_outcome_with_clobber(
                        source,
                        state,
                        XRegisterClobber::From(0),
                        FloatRegisterClobber::All,
                    )?);
                }
            }
            Ok(outcomes)
        }
        _ => unreachable!("InstructionFlow::Suspend must name a wait instruction"),
    }
}

fn local_outcome(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
    kind: ControlFlowEdgeKind,
    transfer: LogicalRegisterTransfer,
    target_state: StructuralState,
) -> Result<Outcome, AnalysisError> {
    let target = local_label_target(module, range, source, label)?;
    Ok(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(target),
            kind,
            transfer,
        },
        target_state: Some(target_state.into()),
    })
}

fn local_label_target(
    module: &DreamModule,
    range: &Range<usize>,
    source: InstructionOffset,
    label: Label,
) -> Result<InstructionOffset, AnalysisError> {
    let target = module
        .label_offsets
        .get(&label)
        .copied()
        .filter(|target| range.contains(target))
        .ok_or(AnalysisError::NonLocalControlTarget {
            instruction: source,
            label,
        })?;
    Ok(InstructionOffset::new(target))
}

fn next_offset(
    range: &Range<usize>,
    source: InstructionOffset,
) -> Result<InstructionOffset, AnalysisError> {
    let target = source
        .index()
        .checked_add(1)
        .filter(|target| *target < range.end)
        .ok_or(AnalysisError::MissingFallThrough {
            instruction: source,
        })?;
    Ok(InstructionOffset::new(target))
}

fn structural_transition(
    module: &DreamModule,
    range: &Range<usize>,
    instruction: &Instruction,
    state: &StructuralState,
    source: InstructionOffset,
) -> Result<StructuralState, AnalysisError> {
    let mut next = state.clone();
    match instruction {
        Instruction::Allocate { stack_need, .. } | Instruction::AllocateHeap { stack_need, .. } => {
            require_no_frame(state.frame, source)?;
            next.frame = InternalFrameState::Open(OpenFrame {
                slots: *stack_need,
                removed: 0,
            });
        }
        Instruction::Deallocate { n } => {
            require_no_handlers(state, source)?;
            require_exact_frame(state.frame, *n, source)?;
            next.frame = InternalFrameState::NoFrame;
        }
        Instruction::Trim { words, remaining } => {
            let frame = require_open_frame(state.frame, source)?;
            let Some(expected) = words.checked_add(*remaining) else {
                return Err(AnalysisError::InvalidTrim {
                    instruction: source,
                    words: *words,
                    remaining: *remaining,
                    actual: frame.slots,
                });
            };
            if expected != frame.slots {
                return Err(AnalysisError::InvalidTrim {
                    instruction: source,
                    words: *words,
                    remaining: *remaining,
                    actual: frame.slots,
                });
            }
            let removed = frame
                .removed
                .checked_add(u32::from(*words))
                .ok_or(AnalysisError::IndexOverflow)?;
            let new_frame = OpenFrame {
                slots: *remaining,
                removed,
            };
            for handler in &state.handlers {
                if public_handler(*handler, InternalFrameState::Open(new_frame)).is_err() {
                    return Err(AnalysisError::HandlerMismatch {
                        instruction: source,
                        kind: handler.kind,
                        tag: public_handler(*handler, state.frame)?.tag,
                    });
                }
            }
            next.frame = InternalFrameState::Open(new_frame);
        }
        Instruction::Catch { y, fail } => {
            install_handler(
                module,
                range,
                &mut next,
                source,
                *y,
                *fail,
                HandlerKind::Catch,
            )?;
        }
        Instruction::Try { y, fail } => {
            install_handler(
                module,
                range,
                &mut next,
                source,
                *y,
                *fail,
                HandlerKind::Try,
            )?;
        }
        Instruction::CatchEnd { y } => {
            consume_handler(&mut next, source, HandlerKind::Catch, *y)?;
        }
        Instruction::TryCase { y } | Instruction::TryEnd { y } => {
            consume_handler(&mut next, source, HandlerKind::Try, *y)?;
        }
        Instruction::Call { .. }
        | Instruction::CallExt { .. }
        | Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::Apply { .. }
        | Instruction::Send
        | Instruction::BsInitWritable
        | Instruction::RawRaise => {
            require_open_frame(state.frame, source)?;
        }
        Instruction::CallOnly { .. }
        | Instruction::CallExtOnly { .. }
        | Instruction::NifStartBifIntercept { .. } => {
            require_no_handlers(state, source)?;
            require_no_frame(state.frame, source)?;
        }
        Instruction::CallFunLast { dealloc, .. }
        | Instruction::CallFun2Last { dealloc, .. }
        | Instruction::ApplyLast { dealloc, .. } => {
            require_no_handlers(state, source)?;
            require_exact_frame(state.frame, *dealloc, source)?;
            next.frame = InternalFrameState::NoFrame;
        }
        Instruction::Return => {
            require_no_handlers(state, source)?;
            require_no_frame(state.frame, source)?;
        }
        _ => {}
    }
    Ok(next)
}

fn install_handler(
    module: &DreamModule,
    range: &Range<usize>,
    state: &mut StructuralState,
    source: InstructionOffset,
    tag: u16,
    fail: Label,
    kind: HandlerKind,
) -> Result<(), AnalysisError> {
    let frame = require_open_frame(state.frame, source)?;
    if tag >= frame.slots {
        return Err(AnalysisError::InvalidYRegister {
            instruction: source,
            register: tag,
            frame: state.frame.public(),
        });
    }
    let target = local_label_target(module, range, source, fail)?;
    let slot_coordinate = frame
        .removed
        .checked_add(u32::from(tag))
        .ok_or(AnalysisError::IndexOverflow)?;
    state.handlers.push(InternalHandler {
        kind,
        target,
        slot_coordinate,
        restore_frame: frame,
    });
    Ok(())
}

fn consume_handler(
    state: &mut StructuralState,
    source: InstructionOffset,
    kind: HandlerKind,
    tag: u16,
) -> Result<(), AnalysisError> {
    let Some(handler) = state.handlers.last().copied() else {
        return Err(AnalysisError::HandlerMismatch {
            instruction: source,
            kind,
            tag,
        });
    };
    let current = public_handler(handler, state.frame)?;
    if current.kind != kind || current.tag != tag {
        return Err(AnalysisError::HandlerMismatch {
            instruction: source,
            kind,
            tag,
        });
    }
    state.handlers.pop();
    Ok(())
}

fn require_open_frame(
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<OpenFrame, AnalysisError> {
    match frame {
        InternalFrameState::Open(frame) => Ok(frame),
        InternalFrameState::NoFrame => Err(AnalysisError::ExpectedOpenFrame {
            instruction: source,
        }),
    }
}

fn validate_call_target(
    module: &DreamModule,
    instruction: &Instruction,
    source: InstructionOffset,
    function: &Mfa,
) -> Result<(), AnalysisError> {
    let valid = match instruction {
        Instruction::Call { arity, label } | Instruction::CallOnly { arity, label } => module
            .functions
            .iter()
            .any(|function| function.entry == *label && function.arity == *arity),
        Instruction::CallExt { arity, dest } | Instruction::CallExtOnly { arity, dest } => {
            *arity == dest.arity
        }
        Instruction::NifStartBifIntercept { arity, .. } => *arity == function.arity,
        Instruction::CallFun { .. }
        | Instruction::CallFun2 { .. }
        | Instruction::CallFunLast { .. }
        | Instruction::CallFun2Last { .. }
        | Instruction::Apply { .. }
        | Instruction::ApplyLast { .. } => true,
        _ => return Ok(()),
    };
    if valid {
        Ok(())
    } else {
        Err(AnalysisError::InvalidCallTarget {
            instruction: source,
            target: call_target(module, instruction, function),
        })
    }
}

fn require_no_frame(
    frame: InternalFrameState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    match frame {
        InternalFrameState::NoFrame => Ok(()),
        InternalFrameState::Open(_) => Err(AnalysisError::ExpectedNoFrame {
            instruction: source,
            actual: frame.public(),
        }),
    }
}

fn require_exact_frame(
    frame: InternalFrameState,
    expected: u16,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    let actual = require_open_frame(frame, source)?.slots;
    if actual == expected {
        Ok(())
    } else {
        Err(AnalysisError::WrongFrameSize {
            instruction: source,
            expected,
            actual,
        })
    }
}

fn require_no_handlers(
    state: &StructuralState,
    source: InstructionOffset,
) -> Result<(), AnalysisError> {
    if state.handlers.is_empty() {
        Ok(())
    } else {
        Err(AnalysisError::ActiveHandlerAtExit {
            instruction: source,
        })
    }
}

/// Reject the first `Y` register an instruction touches that the frame does
/// not hold. `visit_registers` feeds the instruction's uses or definitions.
fn validate_term_registers(
    frame: InternalFrameState,
    source: InstructionOffset,
    visit_registers: impl FnOnce(&mut dyn FnMut(Register)),
) -> Result<(), AnalysisError> {
    let mut invalid = None;
    visit_registers(&mut |register| {
        if invalid.is_none() {
            invalid = invalid_y(register, frame);
        }
    });
    if let Some(register) = invalid {
        Err(AnalysisError::InvalidYRegister {
            instruction: source,
            register,
            frame: frame.public(),
        })
    } else {
        Ok(())
    }
}

fn invalid_y(register: Register, frame: InternalFrameState) -> Option<u16> {
    let Register::Y(index) = register else {
        return None;
    };
    match frame {
        InternalFrameState::Open(frame) if index < frame.slots => None,
        InternalFrameState::NoFrame | InternalFrameState::Open(_) => Some(index),
    }
}

fn exception_outcome(
    instruction: &Instruction,
    source: InstructionOffset,
    state: &StructuralState,
) -> Result<Outcome, AnalysisError> {
    exception_outcome_with_clobber(
        source,
        state,
        exceptional_x_clobber(instruction),
        exceptional_float_clobber(instruction),
    )
}

fn exception_outcome_with_clobber(
    source: InstructionOffset,
    state: &StructuralState,
    x_clobber: XRegisterClobber,
    float_clobber: FloatRegisterClobber,
) -> Result<Outcome, AnalysisError> {
    let Some(handler) = state.handlers.last().copied() else {
        return Ok(Outcome {
            edge: ControlFlowEdge {
                source,
                target: None,
                kind: ControlFlowEdgeKind::ExceptionEscape,
                transfer: LogicalRegisterTransfer {
                    term_definitions: Box::new([]),
                    float_definitions: Box::new([]),
                    x_clobber,
                    float_clobber,
                    frame: FrameTransfer::Preserve,
                },
            },
            target_state: None,
        });
    };
    let source_frame = require_open_frame(state.frame, source)?;
    let restore = frame_restore(source_frame, handler.restore_frame)?;
    let mut restored = state.clone();
    restored.frame = InternalFrameState::Open(handler.restore_frame);
    for active in &restored.handlers {
        public_handler(*active, restored.frame)?;
    }
    Ok(Outcome {
        edge: ControlFlowEdge {
            source,
            target: Some(handler.target),
            kind: ControlFlowEdgeKind::ExceptionToHandler { kind: handler.kind },
            transfer: LogicalRegisterTransfer {
                term_definitions: vec![
                    Register::X(0),
                    Register::X(1),
                    Register::X(2),
                    Register::X(3),
                ]
                .into_boxed_slice(),
                float_definitions: Box::new([]),
                x_clobber,
                float_clobber,
                frame: FrameTransfer::Restore(restore),
            },
        },
        target_state: Some(restored.into()),
    })
}

fn frame_restore(source: OpenFrame, restored: OpenFrame) -> Result<FrameRestore, AnalysisError> {
    let source_extent = source
        .removed
        .checked_add(u32::from(source.slots))
        .ok_or(AnalysisError::IndexOverflow)?;
    let restored_extent = restored
        .removed
        .checked_add(u32::from(restored.slots))
        .ok_or(AnalysisError::IndexOverflow)?;
    let trimmed_slots = source
        .removed
        .checked_sub(restored.removed)
        .and_then(|slots| u16::try_from(slots).ok())
        .ok_or(AnalysisError::IndexOverflow)?;
    if source_extent != restored_extent
        || restored.slots.checked_sub(trimmed_slots) != Some(source.slots)
    {
        return Err(AnalysisError::IndexOverflow);
    }
    FrameRestore::new(source.slots, restored.slots).ok_or(AnalysisError::IndexOverflow)
}

#[cfg(test)]
mod tests;
