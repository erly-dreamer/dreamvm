//! Analysis error contracts: inputs the semantic analysis must reject, and
//! shapes it must keep exact.

use dreamvm_ir::{
    AnalysisError, BsMatchProofGap, CallTarget, ControlFlowEdgeKind, DreamModule, ExtFunc,
    FrameState, FrameTransfer, Instruction, InstructionOffset, InstructionReachability,
    InstructionSubsite, InternalSiteProofGap, Label, Operand, RaiseEffect, Register,
    SemanticEffectKind, UnresolvedOutcomeProof, lower,
};
use dreamvm_loader::parse_beam;

mod support;
use support::lowering::{lower_fixture, make_bif_table, single_function_module, test_atom_image};

#[test]
fn module_semantic_identity_reuses_raw_digest_and_separates_synthetic_modules() {
    let raw_a = lower_fixture("factorial");
    let raw_b = lower_fixture("factorial");
    assert_eq!(raw_a.semantic_identity(), raw_b.semantic_identity());
    assert!(matches!(
        raw_a.semantic_identity().source(),
        dreamvm_ir::BeamSourceIdentity::RawBeam(_)
    ));
    assert_eq!(raw_a.semantic_identity().synthetic_generation(), None);

    let synthetic_a = DreamModule::with_defaults(
        raw_a.atom_image.clone(),
        raw_a.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    let synthetic_b = DreamModule::with_defaults(
        raw_a.atom_image.clone(),
        raw_a.name,
        Vec::new(),
        Vec::new(),
        dreamvm_ir::LabelOffsets::new(),
    );
    assert_ne!(
        synthetic_a.semantic_identity(),
        synthetic_b.semantic_identity()
    );
    assert!(
        synthetic_a
            .semantic_identity()
            .synthetic_generation()
            .is_some()
    );
}

#[test]
fn adjacent_standalone_deallocate_tail_call_keeps_frame_mismatch_fatal() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 1,
            live: 0,
        },
        Instruction::Deallocate { n: 2 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];
    let module = single_function_module("shape", 0, instructions, &[(1, 0)]);
    assert!(
        !module.is_source_atomic_tail_call_deallocation(2),
        "synthetic adjacency has no source tail-call provenance"
    );
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::WrongFrameSize {
            expected: 2,
            actual: 1,
            ..
        })
    ));
}

#[test]
fn wait_preserves_a_valid_no_frame_state() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Wait { start: Label(1) },
    ];
    let module = single_function_module("wait_shape", 0, instructions, &[(1, 0)]);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("wait is valid without an artificial frame");
    let wait = InstructionOffset::new(1);
    assert_eq!(
        facts
            .instruction(wait)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::NoFrame)
    );
    let resume = facts
        .edges()
        .iter()
        .find(|edge| edge.source == wait)
        .expect("wait has a message-resume edge");
    assert_eq!(resume.target, Some(InstructionOffset::new(0)));
    assert_eq!(resume.transfer.frame, FrameTransfer::Preserve);
}

#[test]
fn static_calls_require_a_canonical_target_with_matching_arity() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 1,
            label: Label(1),
        },
    ];
    let module = single_function_module("call_shape", 0, instructions, &[(1, 0)]);
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::InvalidCallTarget {
            target: CallTarget::Local {
                label: Label(1),
                arity: 1,
            },
            ..
        })
    ));
}

#[test]
fn control_flow_rejects_labels_owned_by_another_function() {
    let (atom_image, loci) = test_atom_image(&["nonlocal_shape", "first", "second"]);
    let name = loci[0];
    let first_name = loci[1];
    let second_name = loci[2];
    let functions = vec![
        dreamvm_ir::FunctionIr {
            name: first_name,
            arity: 1,
            entry: Label(1),
        },
        dreamvm_ir::FunctionIr {
            name: second_name,
            arity: 0,
            entry: Label(2),
        },
    ];

    let jump_instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Jump { label: Label(2) },
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut jump_labels = dreamvm_ir::LabelOffsets::new();
    jump_labels.insert(Label(1), 0);
    jump_labels.insert(Label(2), 2);
    let jump_module = DreamModule::with_defaults(
        atom_image.clone(),
        name,
        functions.clone(),
        jump_instructions,
        jump_labels,
    );
    assert!(matches!(
        jump_module.analyze_function(&jump_module.functions[0]),
        Err(AnalysisError::NonLocalControlTarget {
            instruction,
            label: Label(2),
        }) if instruction == InstructionOffset::new(1)
    ));

    let branch_instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::IsInteger {
            fail: Label(2),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let mut branch_labels = dreamvm_ir::LabelOffsets::new();
    branch_labels.insert(Label(1), 0);
    branch_labels.insert(Label(2), 3);
    let branch_module = DreamModule::with_defaults(
        atom_image,
        name,
        functions,
        branch_instructions,
        branch_labels,
    );
    assert!(matches!(
        branch_module.analyze_function(&branch_module.functions[0]),
        Err(AnalysisError::NonLocalControlTarget {
            instruction,
            label: Label(2),
        }) if instruction == InstructionOffset::new(1)
    ));
}

#[test]
fn put_map_assoc_without_validator_proof_retains_exception_outcome() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::PutMapAssoc {
            fail: Label::NO_FAIL,
            src: Operand::Register(Register::X(0)),
            dst: Register::X(0),
            live: 1,
            pairs: Vec::new(),
        },
        Instruction::Return,
    ];
    let module = single_function_module("map_shape", 1, instructions, &[(1, 0)]);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("put_map_assoc analyzes conservatively");
    let map = InstructionOffset::new(1);
    let outcomes: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == map)
        .collect();
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
    );
    assert!(
        outcomes
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::ExceptionEscape))
    );
    assert!(
        facts
            .instruction(map)
            .expect("map facts exist")
            .effects()
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(RaiseEffect::May)))
    );
}

#[test]
fn bif0_has_no_opaque_statepoint_or_exception_outcome() {
    let (atom_image, loci) = test_atom_image(&["bif0_shape", "run", "erlang", "self"]);
    let name = loci[0];
    let function_name = loci[1];
    let erlang = loci[2];
    let self_name = loci[3];
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Bif0 {
            dest: ExtFunc::new(erlang, self_name, 0),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("bif0 is an infallible direct operation");
    let bif = InstructionOffset::new(1);
    let outcomes: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == bif)
        .collect();
    assert_eq!(outcomes.len(), 1);
    assert!(matches!(outcomes[0].kind, ControlFlowEdgeKind::FallThrough));
    let instruction = facts.instruction(bif).expect("bif0 facts exist");
    assert!(instruction.liveness_inputs().is_empty());
    assert!(
        instruction
            .effects()
            .iter()
            .all(|effect| !matches!(effect.kind, SemanticEffectKind::Raise(_)))
    );
}

#[test]
fn incompatible_reachable_frame_join_is_not_pruned() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::IsInteger {
            fail: Label(3),
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Jump { label: Label(4) },
        Instruction::Label { n: 3 },
        Instruction::Jump { label: Label(4) },
        Instruction::Label { n: 4 },
        Instruction::Return,
    ];
    let module = single_function_module("join_shape", 1, instructions, &[(1, 0), (3, 4), (4, 6)]);
    assert!(matches!(
        module.analyze_function(&module.functions[0]),
        Err(AnalysisError::IncompatibleJoin {
            target
        }) if target == InstructionOffset::new(6)
    ));
}

/// The `badmatch` terminal a rejected join lands on, when it is the shared
/// X-only failure block OTP emits: a label, then optional line markers, then a
/// `badmatch` of an X register or a literal.
fn shared_x_only_failure_terminal<'a>(
    lowered: &'a dreamvm_ir::DreamModule,
    function: &dreamvm_ir::FunctionIr,
    target: &dreamvm_ir::InstructionOffset,
) -> Option<&'a Instruction> {
    let range = lowered.function_instruction_range(function)?;
    if !range.contains(&target.index()) {
        return None;
    }
    let mut terminal = lowered.instructions[target.index()..range.end].iter();
    if !matches!(terminal.next(), Some(Instruction::Label { .. })) {
        return None;
    }
    let raiser = terminal.find(|instruction| {
        !matches!(
            instruction,
            Instruction::Label { .. } | Instruction::Line { .. }
        )
    })?;
    match raiser {
        Instruction::Badmatch {
            src: Operand::Literal(_) | Operand::Register(Register::X(_)),
        } => Some(raiser),
        _ => None,
    }
}

#[test]
fn lowered_real_fixture_functions_have_supported_facts_or_exact_terminal_rejection() {
    let mut analyzed_modules = 0usize;
    let mut analyzed_functions = 0usize;
    let mut failures = Vec::new();
    let mut unresolved_tail_calls = Vec::new();
    let mut unresolved_bs_match = Vec::new();
    let mut proven_catch_end_sites = 0usize;
    let mut shared_terminal_rejections: Vec<String> = Vec::new();

    for &name in dreamvm_test_fixtures::list_fixtures() {
        let module = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .unwrap_or_else(|error| panic!("{name}.beam must parse: {error}"));
        let Ok(lowered) = lower(&module, &make_bif_table()) else {
            continue;
        };
        analyzed_modules += 1;
        for function in &lowered.functions {
            match lowered.analyze_function(function) {
                Ok(facts) => {
                    analyzed_functions += 1;
                    proven_catch_end_sites += facts
                        .instructions()
                        .iter()
                        .flat_map(|instruction| instruction.internal_subsites())
                        .filter(|site| {
                            matches!(
                                site.site().subsite(),
                                InstructionSubsite::CatchEndStacktrace
                                    | InstructionSubsite::CatchEndExitTuple
                            )
                        })
                        .count();
                    for proof in facts.unresolved_outcomes() {
                        let tail_call_instruction = match proof {
                            UnresolvedOutcomeProof::AtomicTailCallDeallocation {
                                tail_call_instruction,
                                ..
                            } => tail_call_instruction,
                            UnresolvedOutcomeProof::FoldedBsMatchUtfCommand { .. } => {
                                panic!(
                                    "pinned OTP fixture contains a folded UTF bs_match command: {proof:?}"
                                )
                            }
                            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                                gap:
                                    BsMatchProofGap::LivePrefixInitializationUnproven { .. }
                                    | BsMatchProofGap::SitePrerequisite { .. },
                                ..
                            } => {
                                unresolved_bs_match.push((
                                    name,
                                    lowered.atom(function.name).unwrap().as_str().to_owned(),
                                    function.arity,
                                    proof.clone(),
                                ));
                                continue;
                            }
                            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                                ..
                            } => continue,
                            UnresolvedOutcomeProof::UnprovenBsMatchCommand { .. } => {
                                panic!(
                                    "pinned OTP fixture has a malformed bs_match command: {proof:?}"
                                )
                            }
                            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                                ..
                            } => {
                                panic!("unexpected internal-site prerequisite gap: {proof:?}")
                            }
                        };
                        let dependent = facts
                            .instruction(*tail_call_instruction)
                            .expect("proof names an instruction in the function");
                        assert!(matches!(
                            dependent.reachability,
                            InstructionReachability::ProofDependent { .. }
                        ));
                        assert_eq!(dependent.term_uses(), &[Register::X(0)]);
                        unresolved_tail_calls.push((
                            name,
                            lowered.atom(function.name).unwrap().as_str().to_owned(),
                            function.arity,
                            proof.clone(),
                        ));
                    }
                }
                Err(error) => {
                    if let dreamvm_ir::AnalysisError::IncompatibleJoin { target } = &error
                        && let Some(terminal) =
                            shared_x_only_failure_terminal(&lowered, function, target)
                    {
                        // This optional compiler analysis requires one exact
                        // frame at each instruction. OTP shares an X-only
                        // failure terminal after paths with different trims.
                        // Ordinary bytecode execution owns its runtime frame;
                        // accepting partial compiler facts would lose that law.
                        // The rejection is exact: the join target must be the
                        // label of a `badmatch` that reads only an X register
                        // or a literal, and the function is named in the
                        // expected list below, so a new shape fails loudly.
                        let _ = terminal;
                        shared_terminal_rejections.push(format!(
                            "{name}:{}/{}",
                            lowered.atom(function.name).unwrap().as_str(),
                            function.arity
                        ));
                        continue;
                    }
                    let instruction_offset = match &error {
                        dreamvm_ir::AnalysisError::NonLocalControlTarget {
                            instruction, ..
                        }
                        | dreamvm_ir::AnalysisError::WrongFrameSize { instruction, .. } => {
                            Some(instruction.index())
                        }
                        _ => None,
                    };
                    let instruction =
                        instruction_offset.map(|offset| &lowered.instructions[offset]);
                    let context = instruction_offset.map(|offset| {
                        let start = offset.saturating_sub(5);
                        let end = (offset + 6).min(lowered.instructions.len());
                        &lowered.instructions[start..end]
                    });
                    let function_body = lowered
                        .function_instruction_range(function)
                        .map(|range| &lowered.instructions[range]);
                    failures.push(format!(
                        "{name}:{} / {}: {error}; instruction={instruction:?}; context={context:?}; body={function_body:?}",
                        lowered.atom(function.name).unwrap().as_str(),
                        function.arity
                    ));
                }
            }
        }
    }

    assert!(
        analyzed_modules >= 100,
        "fixture coverage is unexpectedly small"
    );
    assert!(
        analyzed_functions >= 300,
        "function coverage is unexpectedly small"
    );
    shared_terminal_rejections.sort();
    assert_eq!(
        shared_terminal_rejections,
        [
            "classic_descriptor_lifecycle:caller_exit/0",
            "classic_descriptor_lifecycle:connect_inherited_alarm/0",
            "classic_descriptor_lifecycle:header/0",
            "classic_descriptor_lifecycle:linger_flush/0",
            "classic_descriptor_lifecycle:timeout_active/1",
            "classic_descriptor_lifecycle:timeout_close/0",
            "classic_descriptor_lifecycle:timeout_owned/0",
            "get_map_elements_wide:wide_alias/1",
            "native_spawn_contract:native_graph_contract/1",
        ],
        "shared X-only failure terminals changed; update the analysis contract"
    );
    assert!(
        failures.is_empty(),
        "semantic analysis rejected real lowered functions:\n{}",
        failures.join("\n")
    );
    assert!(
        !unresolved_bs_match.is_empty(),
        "fixture coverage must exercise fail-closed bs_match prerequisites"
    );
    assert!(
        proven_catch_end_sites >= 2,
        "fixture coverage must exercise proven-safe catch_end subsites"
    );
    assert_eq!(
        unresolved_tail_calls.len(),
        1,
        "unexpected unresolved tail-call proofs"
    );
    let (fixture, function, arity, proof) = &unresolved_tail_calls[0];
    assert_eq!(*fixture, "otp/application_controller");
    assert_eq!(function, "-load/2-fun-0-");
    assert_eq!(*arity, 2);
    assert!(matches!(
        proof,
        UnresolvedOutcomeProof::AtomicTailCallDeallocation {
            deallocate_slots: 2,
            open_slots: 0,
            target: CallTarget::External {
                target,
            },
            ..
        } if target.module.as_str() == "erlang"
            && target.function.as_str() == "throw"
            && target.arity == 1
    ));
}
