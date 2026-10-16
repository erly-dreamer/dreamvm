use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    BsMatchProofGap, DreamModule, FrameState, FrameTransfer, Instruction, InternalSiteProofGap,
    Operand, Register, lower,
};
use dreamvm_ir::{
    CompilerExecutionIr, ExecutionStatepoint, InstructionReachability, InstructionSubsite,
    MailboxEffect, SemanticEffect, SemanticEffectKind, StatepointRoots, UnresolvedOutcomeProof,
};
use dreamvm_loader::parse_beam;

use super::*;

use crate::compiler_evidence::{
    CompilerActionReconstruction, CompilerAdditionalTermRootResult, CompilerDataflowRootResult,
    CompilerEffectResolution, CompilerExceptionResolution, CompilerExceptionResolutionKind,
    CompilerStatepointPolicy, CompilerStorageLayoutResolution, CompilerSynchronizationResolution,
};
use crate::verify::{
    StatepointSchemaBlockerInventory, checked_observation_add, checked_requested_bytes,
    is_exception_action, required_effect_protocol, reserved_hash_map, reserved_hash_set,
    reserved_vec, resource_rejection, verify_descriptor,
};

fn fixture_module(name: &str) -> DreamModule {
    let bifs = BifTable::new();
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
        .expect("parse committed fixture BEAM");
    lower(&repr, &bifs).expect("lower committed fixture")
}

fn fixture_execution(
    name: &str,
    function_name: &str,
    arity: u32,
) -> (DreamModule, CompilerExecutionIr) {
    let module = fixture_module(name);
    let function = module
        .functions
        .iter()
        .find(|function| {
            module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == function_name)
                && function.arity == arity
        })
        .expect("fixture function");
    let execution = module
        .analyze_function(function)
        .expect("fixture semantic facts")
        .compiler_execution_ir();
    (module, execution)
}

fn test_only_exact_roots(statepoint: &ExecutionStatepoint) -> Vec<StatepointValue> {
    let registers: Vec<_> = match &statepoint.roots {
        StatepointRoots::BackendDataflow => vec![Register::X(0)],
        StatepointRoots::LiveXPrefix(live) => (0..*live)
            .map(|index| Register::X(u16::try_from(index).unwrap()))
            .collect(),
        StatepointRoots::Exact(registers) => registers.to_vec(),
    };
    registers
        .into_iter()
        .map(StatepointValue::TermRegister)
        .collect()
}

fn test_only_location(value: StatepointValue, ordinal: u32) -> StatepointValueLocation {
    let location = match value {
        StatepointValue::TermRegister(Register::X(index)) => {
            StatepointLocation::RunningXBank { index }
        }
        StatepointValue::TermRegister(Register::Y(_)) => StatepointLocation::ActivationWordSpill {
            word: ordinal,
            representation: StatepointValueRepresentation::TermWord,
            mutability: StatepointLocationMutability::Writable,
        },
        StatepointValue::ExceptionClassCode => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::ExceptionClassCode,
            representation: StatepointValueRepresentation::MachineWord,
            mutability: StatepointLocationMutability::ReadOnly,
        },
        StatepointValue::ExceptionReason => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::ExceptionReason,
            representation: StatepointValueRepresentation::TermWord,
            mutability: StatepointLocationMutability::Writable,
        },
        StatepointValue::ExceptionTraceTerm => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::ExceptionTraceTerm,
            representation: StatepointValueRepresentation::TermWord,
            mutability: StatepointLocationMutability::Writable,
        },
        StatepointValue::ExceptionTraceHandle => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::ExceptionTraceHandle,
            representation: StatepointValueRepresentation::MachineWord,
            mutability: StatepointLocationMutability::ReadOnly,
        },
        StatepointValue::HelperResult {
            ordinal: helper,
            representation,
        } => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::HelperResult(helper),
            representation,
            mutability: StatepointLocationMutability::Writable,
        },
        StatepointValue::Continuation {
            ordinal: continuation,
            representation,
        } => StatepointLocation::ResidentWordField {
            field: StatepointResidentField::Continuation(continuation),
            representation,
            mutability: StatepointLocationMutability::Writable,
        },
        _ => StatepointLocation::ActivationWordSpill {
            word: ordinal,
            representation: value.representation(),
            mutability: StatepointLocationMutability::Writable,
        },
    };
    StatepointValueLocation { value, location }
}

fn test_only_storage(
    statepoint: &ExecutionStatepoint,
    locations: &[StatepointValueLocation],
) -> CompilerStorageLayoutResolution {
    let running_x_words = locations
        .iter()
        .filter_map(|binding| match binding.location {
            StatepointLocation::RunningXBank { index } => Some(u32::from(index) + 1),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let activation_spill_words = locations
        .iter()
        .filter_map(|binding| match binding.location {
            StatepointLocation::ActivationWordSpill { word, .. } => Some(word + 1),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let resident_slots = locations
        .iter()
        .filter_map(|binding| match binding.location {
            StatepointLocation::ResidentWordField {
                field,
                representation,
                mutability,
            } => Some(StatepointResidentSlot {
                field,
                representation,
                mutability,
            }),
            _ => None,
        })
        .collect::<Vec<_>>();
    CompilerStorageLayoutResolution::exact(
        statepoint,
        running_x_words,
        activation_spill_words,
        resident_slots,
    )
}

fn test_results_for_exact_sites(execution: &CompilerExecutionIr) -> Vec<StatepointCompilerResult> {
    let mut results = Vec::new();
    for node in execution
        .instructions()
        .iter()
        .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
    {
        for statepoint in node.statepoints() {
            // This is synthetic compiler evidence for verifier tests. It
            // does not assert that the current emitter computed dataflow.
            let Some(site_facts) = node.statepoint_facts(statepoint) else {
                continue;
            };
            let semantic_roots = test_only_exact_roots(statepoint);
            let effects_at_subsite = node
                .effects()
                .iter()
                .filter(|effect| effect.subsite == statepoint.subsite)
                .copied()
                .collect::<Vec<_>>();
            let exception_required = site_facts.actions().iter().any(is_exception_action)
                || effects_at_subsite
                    .iter()
                    .any(|effect| matches!(effect.kind, SemanticEffectKind::Raise(_)));
            let mut materialize = semantic_roots.clone();
            if exception_required {
                materialize.extend([
                    StatepointValue::ExceptionClassCode,
                    StatepointValue::ExceptionReason,
                    StatepointValue::ExceptionTraceTerm,
                ]);
            }
            let additional_roots = materialize
                .iter()
                .copied()
                .filter(|value| {
                    value.representation() == StatepointValueRepresentation::TermWord
                        && !matches!(value, StatepointValue::TermRegister(_))
                })
                .collect::<Vec<_>>();
            let locations = materialize
                .iter()
                .copied()
                .enumerate()
                .map(|(ordinal, value)| test_only_location(value, ordinal as u32))
                .collect::<Vec<_>>();
            let storage = test_only_storage(statepoint, &locations);
            let actions = site_facts
                .actions()
                .iter()
                .enumerate()
                .map(|(ordinal, _)| {
                    CompilerActionReconstruction::exact(
                        StaticActionId(ordinal as u32),
                        materialize.clone(),
                    )
                })
                .collect::<Vec<_>>();
            let effects = effects_at_subsite
                .iter()
                .copied()
                .enumerate()
                .map(|(ordinal, effect)| {
                    CompilerEffectResolution::exact(
                        StaticEffectId(ordinal as u32),
                        required_effect_protocol(effect),
                    )
                })
                .collect::<Vec<_>>();
            let exception = if exception_required {
                CompilerExceptionResolution::reconstruct([
                    StatepointValue::ExceptionClassCode,
                    StatepointValue::ExceptionReason,
                    StatepointValue::ExceptionTraceTerm,
                ])
            } else {
                CompilerExceptionResolution::not_applicable()
            };
            let synchronization = CompilerSynchronizationResolution::exact(
                statepoint,
                [
                    StatepointSyncInput {
                        field: StatepointExecutionField::HeapCursor,
                        source: StatepointSyncInputSource::ExecutionField(
                            StatepointExecutionField::HeapCursor,
                        ),
                    },
                    StatepointSyncInput {
                        field: StatepointExecutionField::ReductionBudget,
                        source: StatepointSyncInputSource::ExecutionField(
                            StatepointExecutionField::ReductionBudget,
                        ),
                    },
                ],
                [
                    StatepointSyncOutput {
                        field: StatepointExecutionField::HeapCursor,
                        writer: StatepointSyncOutputWriter::RuntimeOperation,
                    },
                    StatepointSyncOutput {
                        field: StatepointExecutionField::ActionState,
                        writer: StatepointSyncOutputWriter::RuntimeOperation,
                    },
                ],
            );
            let mut result = StatepointCompilerResult::new(statepoint.clone())
                .with_additional_term_roots(CompilerAdditionalTermRootResult::exact(
                    statepoint,
                    additional_roots,
                ))
                .with_storage(storage)
                .with_materialization(materialize.clone(), locations)
                .with_synchronization(synchronization)
                .with_reload(semantic_roots.clone())
                .with_actions(actions)
                .with_effects(effects)
                .with_policy(CompilerStatepointPolicy::exact(
                    statepoint,
                    StatepointReductionRule::NoAdditionalCharge,
                    StatepointInterruptRule::PollBefore,
                ))
                .with_exception(exception);
            if matches!(statepoint.roots, StatepointRoots::BackendDataflow) {
                let registers = semantic_roots
                    .iter()
                    .map(|value| match value {
                        StatepointValue::TermRegister(register) => *register,
                        _ => unreachable!("test backend roots are term registers"),
                    })
                    .collect::<Vec<_>>();
                result = result.with_backend_dataflow(CompilerDataflowRootResult::exact(
                    statepoint, registers,
                ));
            }
            results.push(result);
        }
    }
    results
}

fn complete_test_results(execution: &CompilerExecutionIr) -> Vec<StatepointCompilerResult> {
    let expected = execution
        .instructions()
        .iter()
        .filter(|node| matches!(node.reachability, InstructionReachability::Reachable(_)))
        .map(|node| node.statepoints().len())
        .sum::<usize>();
    let results = test_results_for_exact_sites(execution);
    assert_eq!(
        results.len(),
        expected,
        "test fixture contains a statepoint without exact semantic site facts"
    );
    results
}

fn rejection_has(
    rejection: &StatepointSchemaRejection,
    predicate: impl Fn(&StatepointSchemaBlocker) -> bool,
) -> bool {
    rejection.blockers().iter().any(predicate)
}

fn expect_rejection(
    execution: &CompilerExecutionIr,
    results: &[StatepointCompilerResult],
) -> StatepointSchemaRejection {
    verify_statepoint_schema(execution, results)
        .expect_err("mutated compiler evidence must fail closed")
}

#[test]
fn real_instruction_statepoint_issues_one_transient_exact_certificate() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over16", 17);
    let results = complete_test_results(&execution);
    let certificate = verify_statepoint_schema(&execution, &results)
        .expect("complete instruction statepoint certifies");

    assert_eq!(certificate.identity().schema(), STATEPOINT_SCHEMA_VERSION);
    assert_eq!(certificate.descriptors().len(), 1);
    let descriptor = &certificate.descriptors()[0];
    assert_eq!(descriptor.id().get(), 0);
    assert_eq!(descriptor.roots().len(), 17);
    assert_eq!(
        descriptor.roots(),
        &(0..17)
            .map(|index| StatepointValue::TermRegister(Register::X(index)))
            .collect::<Vec<_>>()
    );
    assert_eq!(descriptor.storage().running_x_words, 17);
    assert_eq!(descriptor.storage().activation_spill_words, 0);
    let instruction = execution
        .instruction(descriptor.source().offset)
        .expect("descriptor source instruction");
    assert!(
        descriptor
            .actions()
            .iter()
            .map(StatepointActionRequirement::semantic)
            .eq(instruction.actions())
    );
    assert!(
        descriptor
            .effects()
            .iter()
            .map(|requirement| {
                (
                    requirement.effect(),
                    requirement.semantic(),
                    requirement.protocol(),
                )
            })
            .eq(instruction
                .effects()
                .iter()
                .filter(|effect| effect.subsite == descriptor.subsite())
                .copied()
                .enumerate()
                .map(|(ordinal, effect)| {
                    (
                        StaticEffectId(ordinal as u32),
                        effect,
                        required_effect_protocol(effect),
                    )
                }))
    );
    let bound = certificate.bind(&execution).unwrap();
    assert_eq!(bound.descriptors(), certificate.descriptors());

    let observation = certificate.observation();
    assert_eq!(observation.descriptors, 1);
    assert_eq!(observation.roots, 17);
    assert_eq!(observation.locations, 17);
    assert!(observation.certificate_owner_bytes > 0);
    assert!(observation.descriptor_owner_requested_bytes > 0);
    assert!(observation.boxed_payload_requested_bytes > 0);
    assert!(observation.borrowed_execution_ir_requested_bytes > 0);
}

#[test]
fn real_sparse_subsites_publish_safe_facts_and_require_compiler_results() {
    let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
    let sparse = execution
        .statepoints()
        .filter(|statepoint| matches!(statepoint.roots, StatepointRoots::Exact(_)))
        .cloned()
        .collect::<Vec<_>>();
    assert!(sparse.iter().any(|statepoint| {
        statepoint.roots == StatepointRoots::Exact(vec![Register::X(1), Register::X(2)])
    }));
    assert!(
        sparse
            .iter()
            .any(|statepoint| { statepoint.roots == StatepointRoots::Exact(vec![Register::X(1)]) })
    );
    assert!(sparse.iter().all(|statepoint| match &statepoint.roots {
        StatepointRoots::Exact(roots) => !roots.contains(&Register::X(0)),
        _ => false,
    }));
    for statepoint in &sparse {
        let node = execution
            .instruction(statepoint.source.offset)
            .expect("sparse statepoint source belongs to execution IR");
        let facts = node
            .statepoint_facts(statepoint)
            .expect("collector-safe catch_end subsite facts");
        assert_eq!(facts.site(), statepoint.site());
        assert_eq!(facts.actions().len(), 1);
        assert_eq!(facts.actions()[0].source, statepoint.site());
        assert!(
            !execution.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                    instruction,
                    subsite,
                    gap: dreamvm_ir::InternalSiteProofGap::WholeFrameYInitializationUnavailable,
                } if *instruction == statepoint.source.offset && *subsite == statepoint.subsite
            ))
        );
    }

    let rejection = expect_rejection(&execution, &[]);
    for statepoint in &sparse {
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingStatepointResult { statepoint: missing }
                if missing == statepoint
        )));
    }
    assert!(!rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::StatepointSiteFactsUnavailable { statepoint }
            if matches!(
                statepoint.subsite,
                InstructionSubsite::CatchEndStacktrace
                    | InstructionSubsite::CatchEndExitTuple
            )
    )));
    assert!(!rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::UnresolvedOutcome {
            proof: UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                subsite: InstructionSubsite::CatchEndStacktrace
                    | InstructionSubsite::CatchEndExitTuple,
                ..
            }
        }
    )));
}

#[test]
fn real_bs_match_subsites_fail_closed_without_outer_validator_proofs() {
    let (_module, execution) = fixture_execution("bin_match", "parse_header", 1);
    assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            gap: dreamvm_ir::BsMatchProofGap::SitePrerequisite { .. },
            ..
        }
    )));
    let commands = execution
        .instructions()
        .iter()
        .flat_map(|node| node.statepoints().iter())
        .filter(|statepoint| matches!(statepoint.subsite, InstructionSubsite::BsMatchCommand(_)))
        .collect::<Vec<_>>();
    assert_eq!(commands.len(), 3);
    assert_eq!(
        commands
            .iter()
            .map(|statepoint| (statepoint.subsite, statepoint.roots.clone()))
            .collect::<Vec<_>>(),
        [
            (
                InstructionSubsite::BsMatchCommand(1),
                StatepointRoots::LiveXPrefix(1),
            ),
            (
                InstructionSubsite::BsMatchCommand(2),
                StatepointRoots::LiveXPrefix(2),
            ),
            (
                InstructionSubsite::BsMatchCommand(3),
                StatepointRoots::LiveXPrefix(3),
            ),
        ]
    );
    for (statepoint, live) in commands.iter().zip([1, 2, 3]) {
        let node = execution
            .instruction(statepoint.source.offset)
            .expect("statepoint source belongs to execution IR");
        assert!(node.statepoint_facts(statepoint).is_none());
        let InstructionSubsite::BsMatchCommand(command) = statepoint.subsite else {
            unreachable!("filtered command statepoint")
        };
        for gap in [
            InternalSiteProofGap::MatchContextTypeUnavailable,
            InternalSiteProofGap::WholeFrameYInitializationUnavailable,
        ] {
            assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                    command: actual_command,
                    gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                    ..
                } if *actual_command == command && *actual_gap == gap
            )));
        }
        assert!(execution.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                command: actual_command,
                gap: BsMatchProofGap::LivePrefixInitializationUnproven {
                    live: actual_live,
                },
                ..
            } if *actual_command == command && *actual_live == live
        )));
    }
    assert!(
        !execution.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                gap: BsMatchProofGap::PriorCommandUnresolved { .. },
                ..
            }
        ))
    );

    let rejection = expect_rejection(&execution, &[]);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::UnresolvedOutcome {
            proof: UnresolvedOutcomeProof::UnprovenBsMatchCommand { .. }
        }
    )));
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::StatepointSiteFactsUnavailable { statepoint }
            if matches!(statepoint.subsite, InstructionSubsite::BsMatchCommand(_))
    )));
}

#[test]
fn backend_dataflow_needs_an_exact_compiler_owned_result() {
    let (_module, execution) = fixture_execution("wait_timeout_test", "block", 0);
    let complete = complete_test_results(&execution);
    assert!(
        complete
            .iter()
            .any(|result| matches!(result.statepoint.roots, StatepointRoots::BackendDataflow))
    );
    let rejection = expect_rejection(&execution, &complete);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingSingleCommitPolicy {
            semantic: SemanticEffect {
                kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
                ..
            },
            ..
        }
    )));

    let mut missing = complete;
    let result = missing
        .iter_mut()
        .find(|result| matches!(result.statepoint.roots, StatepointRoots::BackendDataflow))
        .unwrap();
    result.backend_dataflow = None;
    let rejection = expect_rejection(&execution, &missing);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::BackendDataflowUnresolved { .. }
    )));
}

#[test]
fn compiler_created_dynamic_terms_join_the_exact_root_inventory() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let complete = complete_test_results(&execution);
    let mut missing_root = complete.clone();
    let value = StatepointValue::CompilerValue {
        ordinal: 99,
        representation: StatepointValueRepresentation::TermWord,
    };
    let result = &mut missing_root[0];
    let mut materialize = result.materialize.as_ref().unwrap().to_vec();
    materialize.push(value);
    result.materialize = Some(materialize.into_boxed_slice());
    let word = result
        .storage
        .as_ref()
        .unwrap()
        .layout
        .activation_spill_words;
    result
        .storage
        .as_mut()
        .unwrap()
        .layout
        .activation_spill_words += 1;
    let mut locations = result.locations.as_ref().unwrap().to_vec();
    locations.push(StatepointValueLocation {
        value,
        location: StatepointLocation::ActivationWordSpill {
            word,
            representation: StatepointValueRepresentation::TermWord,
            mutability: StatepointLocationMutability::Writable,
        },
    });
    result.locations = Some(locations.into_boxed_slice());

    let rejection = expect_rejection(&execution, &missing_root);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::UnrootedDynamicTerm { value: missing, .. }
            if *missing == value
    )));

    let result = &mut missing_root[0];
    let statepoint = result.statepoint.clone();
    let mut additional = result
        .additional_term_roots
        .as_ref()
        .unwrap()
        .roots
        .to_vec();
    additional.push(value);
    result.additional_term_roots = Some(CompilerAdditionalTermRootResult::exact(
        &statepoint,
        additional,
    ));
    let certificate = verify_statepoint_schema(&execution, &missing_root)
        .expect("exact compiler term liveness makes the dynamic value a root");
    assert!(certificate.descriptors()[0].roots().contains(&value));
}

#[test]
fn static_storage_bounds_and_term_owners_fail_closed() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let complete = complete_test_results(&execution);

    let mut running_oob = complete.clone();
    running_oob[0]
        .storage
        .as_mut()
        .unwrap()
        .layout
        .running_x_words = 0;
    assert!(rejection_has(
        &expect_rejection(&execution, &running_oob),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::RunningBankOutOfBounds { .. }
        )
    ));

    let mut foreign_storage = complete.clone();
    foreign_storage[0].storage.as_mut().unwrap().subsite = InstructionSubsite::BsMatchCommand(0);
    assert!(rejection_has(
        &expect_rejection(&execution, &foreign_storage),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::StorageLayoutIdentityMismatch { .. }
        )
    ));

    let mut spill_oob = complete.clone();
    spill_oob[0].locations.as_mut().unwrap()[0].location =
        StatepointLocation::ActivationWordSpill {
            word: 0,
            representation: StatepointValueRepresentation::TermWord,
            mutability: StatepointLocationMutability::Writable,
        };
    assert!(rejection_has(
        &expect_rejection(&execution, &spill_oob),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::ActivationSpillOutOfBounds { .. }
        )
    ));

    let mut raw_term = complete.clone();
    raw_term[0].locations.as_mut().unwrap()[0].location = StatepointLocation::Constant {
        bits: 0x1000,
        representation: StatepointValueRepresentation::TermWord,
    };
    assert!(rejection_has(
        &expect_rejection(&execution, &raw_term),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::UnvalidatedTermConstant { bits: 0x1000, .. }
        )
    ));

    let mut unbound_literal = complete.clone();
    unbound_literal[0].locations.as_mut().unwrap()[0].location =
        StatepointLocation::BindingLiteral { ordinal: 7 };
    assert!(rejection_has(
        &expect_rejection(&execution, &unbound_literal),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::UnboundLiteralLocation { ordinal: 7, .. }
        )
    ));

    let mut incompatible_resident = complete;
    let value = StatepointValue::CompilerValue {
        ordinal: 3,
        representation: StatepointValueRepresentation::UnboxedInteger,
    };
    let result = &mut incompatible_resident[0];
    let mut materialize = result.materialize.as_ref().unwrap().to_vec();
    materialize.push(value);
    result.materialize = Some(materialize.into_boxed_slice());
    let slot = StatepointResidentSlot {
        field: StatepointResidentField::HelperResult(3),
        representation: StatepointValueRepresentation::UnboxedInteger,
        mutability: StatepointLocationMutability::Writable,
    };
    let mut slots = result
        .storage
        .as_ref()
        .unwrap()
        .layout
        .resident_slots
        .to_vec();
    slots.push(slot);
    result.storage.as_mut().unwrap().layout.resident_slots = slots.into_boxed_slice();
    let mut locations = result.locations.as_ref().unwrap().to_vec();
    locations.push(StatepointValueLocation {
        value,
        location: StatepointLocation::ResidentWordField {
            field: slot.field,
            representation: slot.representation,
            mutability: slot.mutability,
        },
    });
    result.locations = Some(locations.into_boxed_slice());
    assert!(rejection_has(
        &expect_rejection(&execution, &incompatible_resident),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::ResidentFieldValueMismatch { value: found, .. }
                if *found == value
        )
    ));
}

#[test]
fn every_root_location_mutation_fails_closed() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let complete = complete_test_results(&execution);
    let roots = test_only_exact_roots(&complete[0].statepoint);

    for root in roots.iter().copied() {
        let mut mutated = complete.clone();
        let locations = mutated[0].locations.as_mut().unwrap();
        *locations = locations
            .iter()
            .copied()
            .filter(|binding| binding.value != root)
            .collect::<Vec<_>>()
            .into_boxed_slice();
        let rejection = expect_rejection(&execution, &mutated);
        assert!(rejection_has(&rejection, |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::MissingLocation { value, .. } if *value == root
        )));
    }

    let root = roots[0];
    let mut duplicate = complete.clone();
    let first = duplicate[0].locations.as_ref().unwrap()[0];
    let mut locations = duplicate[0].locations.as_ref().unwrap().to_vec();
    locations.push(first);
    duplicate[0].locations = Some(locations.into_boxed_slice());
    assert!(rejection_has(
        &expect_rejection(&execution, &duplicate),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::DuplicateLocationForValue { value, .. }
                if *value == root
        )
    ));

    let mut mistyped = complete.clone();
    mistyped[0].locations.as_mut().unwrap()[0].location = StatepointLocation::ActivationWordSpill {
        word: 0,
        representation: StatepointValueRepresentation::UnboxedFloat,
        mutability: StatepointLocationMutability::Writable,
    };
    assert!(rejection_has(
        &expect_rejection(&execution, &mistyped),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::LocationRepresentationMismatch { .. }
        )
    ));

    let mut immutable = complete.clone();
    immutable[0].locations.as_mut().unwrap()[0].location =
        StatepointLocation::BindingLiteral { ordinal: 0 };
    assert!(rejection_has(
        &expect_rejection(&execution, &immutable),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::ImmutableRootLocation { .. }
        )
    ));

    let mut wrong_bank = complete.clone();
    wrong_bank[0].locations.as_mut().unwrap()[0].location =
        StatepointLocation::RunningXBank { index: 1 };
    assert!(rejection_has(
        &expect_rejection(&execution, &wrong_bank),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::RunningBankRegisterMismatch { .. }
        )
    ));

    let mut aliased = complete;
    let first_location = aliased[0].locations.as_ref().unwrap()[0].location;
    aliased[0].locations.as_mut().unwrap()[1].location = first_location;
    assert!(rejection_has(
        &expect_rejection(&execution, &aliased),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::AliasedCanonicalLocation { .. }
        )
    ));
}

#[test]
fn every_required_inventory_mutation_fails_closed() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let complete = complete_test_results(&execution);
    let root = test_only_exact_roots(&complete[0].statepoint)[0];

    let mut missing_root = complete.clone();
    let values = missing_root[0].materialize.as_ref().unwrap();
    missing_root[0].materialize = Some(
        values
            .iter()
            .copied()
            .filter(|value| *value != root)
            .collect::<Vec<_>>()
            .into_boxed_slice(),
    );
    assert!(rejection_has(
        &expect_rejection(&execution, &missing_root),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::RootNotMaterialized { root: value, .. }
                if *value == root
        )
    ));

    let action_count = complete[0].actions.as_ref().unwrap().len();
    assert!(action_count > 0);
    for removed in 0..action_count {
        let mut mutated = complete.clone();
        let mut actions = mutated[0].actions.as_ref().unwrap().to_vec();
        actions.remove(removed);
        mutated[0].actions = Some(actions.into_boxed_slice());
        assert!(rejection_has(
            &expect_rejection(&execution, &mutated),
            |blocker| matches!(blocker, StatepointSchemaBlocker::MissingAction { .. })
        ));
    }

    let effect_count = complete[0].effects.as_ref().unwrap().len();
    assert!(effect_count > 0);
    for removed in 0..effect_count {
        let mut mutated = complete.clone();
        let mut effects = mutated[0].effects.as_ref().unwrap().to_vec();
        effects.remove(removed);
        mutated[0].effects = Some(effects.into_boxed_slice());
        assert!(rejection_has(
            &expect_rejection(&execution, &mutated),
            |blocker| matches!(blocker, StatepointSchemaBlocker::MissingEffect { .. })
        ));
    }

    let mut wrong_protocol = complete.clone();
    let protocol = &mut wrong_protocol[0].effects.as_mut().unwrap()[0].protocol;
    *protocol = if *protocol == StatepointEffectProtocol::SingleCommit {
        StatepointEffectProtocol::InternalMutation
    } else {
        StatepointEffectProtocol::SingleCommit
    };
    assert!(rejection_has(
        &expect_rejection(&execution, &wrong_protocol),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::EffectProtocolMismatch { .. }
        )
    ));

    let mut wrong_sync_source = complete.clone();
    wrong_sync_source[0]
        .synchronization
        .as_mut()
        .unwrap()
        .inputs[0]
        .source =
        StatepointSyncInputSource::ExecutionField(StatepointExecutionField::ReductionBudget);
    assert!(rejection_has(
        &expect_rejection(&execution, &wrong_sync_source),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::SyncInputFieldMismatch { .. }
        )
    ));

    let mut unknown_sync_writer = complete.clone();
    unknown_sync_writer[0]
        .synchronization
        .as_mut()
        .unwrap()
        .outputs[0]
        .writer = StatepointSyncOutputWriter::Action(StaticActionId(u32::MAX));
    assert!(rejection_has(
        &expect_rejection(&execution, &unknown_sync_writer),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::SyncOutputActionOutOfRange { .. }
        )
    ));

    let mut foreign_policy = complete.clone();
    foreign_policy[0].policy.as_mut().unwrap().subsite = InstructionSubsite::BsMatchCommand(0);
    assert!(rejection_has(
        &expect_rejection(&execution, &foreign_policy),
        |blocker| matches!(
            blocker,
            StatepointSchemaBlocker::PolicyIdentityMismatch { .. }
        )
    ));

    let clearers: [fn(&mut StatepointCompilerResult); 6] = [
        |result: &mut StatepointCompilerResult| result.additional_term_roots = None,
        |result: &mut StatepointCompilerResult| result.storage = None,
        |result: &mut StatepointCompilerResult| result.synchronization = None,
        |result: &mut StatepointCompilerResult| result.reload = None,
        |result: &mut StatepointCompilerResult| result.policy = None,
        |result: &mut StatepointCompilerResult| result.exception = None,
    ];
    for clear in clearers {
        let mut mutated = complete.clone();
        clear(&mut mutated[0]);
        assert!(!expect_rejection(&execution, &mutated).blockers().is_empty());
    }

    let mut deterministic = complete;
    deterministic[0].synchronization = None;
    deterministic[0].policy = None;
    deterministic[0].reload = None;
    assert_eq!(
        expect_rejection(&execution, &deterministic),
        expect_rejection(&execution, &deterministic),
        "lookup hash seeds must not influence blocker ordering"
    );
}

#[test]
fn certificate_rebinding_compares_complete_semantic_facts() {
    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let results = complete_test_results(&execution);
    let certificate = verify_statepoint_schema(&execution, &results).unwrap();

    let mut changed_module = fixture_module("register_storage_pressure");
    let function = changed_module
        .functions
        .iter()
        .find(|function| {
            changed_module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "over8")
                && function.arity == 9
        })
        .unwrap()
        .clone();
    let range = changed_module
        .function_instruction_range(&function)
        .unwrap();
    let changed = changed_module.instructions[range]
        .iter_mut()
        .find_map(|instruction| match instruction {
            Instruction::PutTuple { dst, .. } => Some(dst),
            Instruction::Move {
                src: Operand::Register(_),
                dst,
            } => Some(dst),
            _ => None,
        })
        .expect("fixture has a semantic register definition");
    *changed = Register::X(31);
    let changed_execution = changed_module
        .analyze_function(&function)
        .expect("mutated fixture remains structurally analyzable")
        .compiler_execution_ir();

    assert_eq!(execution.source, changed_execution.source);
    assert_eq!(execution.function, changed_execution.function);
    assert_eq!(
        execution.instruction_range(),
        changed_execution.instruction_range()
    );
    assert!(
        execution
            .instructions()
            .iter()
            .map(|instruction| instruction.source)
            .eq(changed_execution
                .instructions()
                .iter()
                .map(|instruction| instruction.source))
    );
    assert!(matches!(
        certificate.bind(&changed_execution),
        Err(StatepointSchemaBindingError::SemanticFacts)
    ));
}

#[test]
fn exception_recipes_reference_exact_retained_handler_actions() {
    let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
    let results = test_results_for_exact_sites(&execution);
    let result = results
        .iter()
        .find(|result| {
            result.statepoint.subsite == InstructionSubsite::Instruction
                && execution
                    .instruction(result.statepoint.source.offset)
                    .is_some_and(|instruction| {
                        instruction.actions().iter().any(|action| {
                            is_exception_action(action)
                                && matches!(&action.transfer.frame, FrameTransfer::Restore(_))
                        })
                    })
        })
        .expect("catch fixture has an instruction exception statepoint");
    let instruction = execution
        .instruction(result.statepoint.source.offset)
        .expect("statepoint source instruction");
    let pre_state = match instruction.reachability {
        InstructionReachability::Reachable(state) => state,
        _ => panic!("selected statepoint must be reachable"),
    };
    assert!(pre_state.active_handler.is_some());

    let mut blockers =
        StatepointSchemaBlockerInventory::new(0).expect("reserve test descriptor blockers");
    let descriptor = verify_descriptor(
        StaticStatepointId(0),
        pre_state,
        instruction.actions(),
        instruction.effects(),
        result,
        &mut blockers,
    )
    .unwrap_or_else(|| panic!("complete descriptor rejected: {blockers:?}"));
    let StatepointExceptionRequirement::Reconstruct { actions, .. } = descriptor.exception() else {
        panic!("handler action must retain an exception recipe");
    };
    assert!(!actions.is_empty());
    assert!(actions.iter().all(|action| {
        let requirement = &descriptor.actions()[action.get() as usize];
        requirement.action() == *action && is_exception_action(requirement.semantic())
    }));
    assert!(actions.iter().any(|action| {
        matches!(
            &descriptor.actions()[action.get() as usize]
                .semantic()
                .transfer
                .frame,
            FrameTransfer::Restore(_)
        )
    }));
}

#[test]
fn missing_runtime_policies_remain_typed_fail_closed_inputs() {
    let (_module, execution) = fixture_execution("wait_timeout_test", "block", 0);
    let complete = complete_test_results(&execution);
    let rejection = expect_rejection(&execution, &complete);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingSingleCommitPolicy {
            semantic: SemanticEffect {
                kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
                ..
            },
            ..
        }
    )));

    let (_module, execution) = fixture_execution("register_storage_pressure", "over8", 9);
    let mut missing_policy = complete_test_results(&execution);
    missing_policy[0].policy = None;
    let rejection = expect_rejection(&execution, &missing_policy);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingPolicyResolution { .. }
    )));
}

#[test]
fn schema_observation_and_inventory_bounds_fail_closed() {
    let field = StatepointSchemaObservationField::BoxedPayloadRequestedBytes;
    assert_eq!(
        checked_requested_bytes(field, usize::MAX, 2),
        Err(StatepointSchemaResourceError::ObservationOverflow { field })
    );
    let mut counter = usize::MAX;
    assert_eq!(
        checked_observation_add(field, &mut counter, 1),
        Err(StatepointSchemaResourceError::ObservationOverflow { field })
    );
    assert_eq!(counter, usize::MAX);
    assert!(matches!(
        reserved_vec::<u8>(StatepointVerifierInventory::Descriptors, usize::MAX),
        Err(StatepointSchemaResourceError::InventoryReservationFailed {
            inventory: StatepointVerifierInventory::Descriptors,
            requested: usize::MAX,
        })
    ));
    assert!(matches!(
        reserved_hash_set::<u8>(
            StatepointVerifierInventory::SemanticStatepointKeys,
            usize::MAX,
        ),
        Err(StatepointSchemaResourceError::InventoryReservationFailed {
            inventory: StatepointVerifierInventory::SemanticStatepointKeys,
            requested: usize::MAX,
        })
    ));
    assert!(matches!(
        reserved_hash_map::<u8, u8>(StatepointVerifierInventory::CompilerResults, usize::MAX,),
        Err(StatepointSchemaResourceError::InventoryReservationFailed {
            inventory: StatepointVerifierInventory::CompilerResults,
            requested: usize::MAX,
        })
    ));

    let mut blockers =
        StatepointSchemaBlockerInventory::new(0).expect("reserve the emergency blocker slot");
    assert!(!blockers.ensure_spare(usize::MAX));
    blockers.push(StatepointSchemaBlocker::TooManyStatepoints);
    let rejection = blockers.into_rejection();
    assert_eq!(rejection.blockers().len(), 1);
    assert!(matches!(
        rejection.blockers()[0],
        StatepointSchemaBlocker::InventoryReservationFailed {
            inventory: StatepointVerifierInventory::Blockers,
            requested: usize::MAX,
        }
    ));

    let resource = StatepointSchemaResourceError::ObservationOverflow { field };
    let rejection = resource_rejection(resource);
    assert!(rejection.blockers().is_empty());
    assert_eq!(rejection.resource_error(), Some(resource));
}

#[test]
fn effect_protocols_preserve_commit_suspend_and_raise_boundaries() {
    let protocol = |kind| {
        required_effect_protocol(SemanticEffect {
            subsite: InstructionSubsite::Instruction,
            kind,
        })
    };
    assert_eq!(
        protocol(SemanticEffectKind::Mailbox(MailboxEffect::Commit)),
        StatepointEffectProtocol::SingleCommit
    );
    assert_eq!(
        protocol(SemanticEffectKind::SendCommit),
        StatepointEffectProtocol::SingleCommit
    );
    assert_eq!(
        protocol(SemanticEffectKind::Suspend),
        StatepointEffectProtocol::Suspension
    );
    assert_eq!(
        protocol(SemanticEffectKind::Raise(dreamvm_ir::RaiseEffect::May)),
        StatepointEffectProtocol::Exception
    );
}

#[test]
fn exception_values_have_one_unambiguous_representation() {
    assert_eq!(
        StatepointValue::ExceptionClassCode.representation(),
        StatepointValueRepresentation::MachineWord
    );
    assert_eq!(
        StatepointValue::ExceptionReason.representation(),
        StatepointValueRepresentation::TermWord
    );
    assert_eq!(
        StatepointValue::ExceptionTraceTerm.representation(),
        StatepointValueRepresentation::TermWord
    );
    assert_eq!(
        StatepointValue::ExceptionTraceHandle.representation(),
        StatepointValueRepresentation::MachineWord
    );

    let (_module, execution) = fixture_execution("try_catch_test", "catch_throw", 1);
    let mut empty_recipe = test_results_for_exact_sites(&execution);
    let result = empty_recipe
        .iter_mut()
        .find(|result| {
            matches!(
                result.exception.as_ref().map(|resolution| &resolution.kind),
                Some(CompilerExceptionResolutionKind::Reconstruct { .. })
            )
        })
        .expect("real catch fixture has an exception reconstruction site");
    result.exception = Some(CompilerExceptionResolution::reconstruct([]));
    let rejection = expect_rejection(&execution, &empty_recipe);
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingExceptionClass { .. }
    )));
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingExceptionReason { .. }
    )));
    assert!(rejection_has(&rejection, |blocker| matches!(
        blocker,
        StatepointSchemaBlocker::MissingExceptionTrace { .. }
    )));
}

#[test]
fn prepared_effect_loop_plan_seals_counter_roles_and_ref_transfer() {
    let bifs = BifTable::new();
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
        .expect("parse committed counter fixture");
    let module = lower(&repr, &bifs).expect("lower committed counter fixture");
    let function = module
        .functions
        .iter()
        .find(|function| {
            module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "add_loop")
                && function.arity == 2
        })
        .expect("counter loop source member");

    let plan = prepare_prepared_effect_loop_plan(&module, function, &bifs)
        .expect("source-derived complete counter loop");
    let shape = plan.shape();
    assert_eq!(plan.call_target().module(), "counters");
    assert_eq!(plan.call_target().function(), "add");
    assert_eq!(plan.call_target().arity(), 3);
    assert_eq!(shape.count_argument, 1);
    assert_eq!(shape.resource_argument, 0);
    assert_eq!(shape.frame_slots, 2);
    assert_eq!(
        plan.tail_arguments(),
        &[
            PreparedEffectLoopValue::Argument(0),
            PreparedEffectLoopValue::CounterMinusOne(1),
        ]
    );

    let effect = &plan.sites()[shape.effect_call as usize];
    assert_eq!(
        effect.registers_before.value(Register::X(0)),
        Some(PreparedEffectLoopValue::Argument(0))
    );
    assert_eq!(
        effect.registers_before.value(Register::X(1)),
        Some(PreparedEffectLoopValue::Small(1))
    );
    assert_eq!(
        effect.registers_before.value(Register::X(2)),
        Some(PreparedEffectLoopValue::Small(1))
    );

    let roots = plan.resource_root_recipe();
    assert_eq!(roots.argument, 0);
    assert_eq!(roots.tail_argument, 0);
    assert_ne!(roots.before_call_registers, 0);
    assert_ne!(roots.after_call_registers, 0);
    assert_eq!(roots.after_call_registers & (1 << 0), 0);
    assert_ne!(roots.before_tail_registers, 0);
    assert_eq!(roots.call_frame, FrameState::Open { slots: 2 });
    assert_eq!(roots.after_call_frame, FrameState::Open { slots: 2 });
    assert_ne!(roots.after_call_registers & (1 << 17), 0);
}
