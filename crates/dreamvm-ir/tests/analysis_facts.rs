//! Semantic-fact analysis over real fixtures and constructed bs_match proof gaps.

use dreamvm_ir::{
    BsFieldFlags, BsMatchCommand, BsMatchProofGap, BsMatchRemainingProof, CallTarget,
    ControlFlowEdgeKind, DreamModule, FloatRegisterClobber, FrameState, FrameTransfer,
    HandlerEffect, HandlerKind, HeapEffect, HeapValueKind, Instruction, InstructionFlow,
    InstructionOffset, InstructionReachability, InstructionSubsite, InternalSiteProofGap, Label,
    LivenessInput, MailboxEffect, ModuleValue, Operand, RaiseEffect, Register, ResumeKind,
    RuntimeCallKind, SemanticEffect, SemanticEffectKind, StatepointReason, StatepointRoots,
    UnresolvedOutcomeProof, XRegisterClobber,
};

mod support;
use support::lowering::{lower_fixture, single_function_module, test_atom_image};

fn named_function<'a>(
    module: &'a DreamModule,
    name: &str,
    arity: u32,
) -> &'a dreamvm_ir::FunctionIr {
    module
        .functions
        .iter()
        .find(|function| {
            module.atom(function.name).unwrap().as_str() == name && function.arity == arity
        })
        .unwrap_or_else(|| panic!("missing {name}/{arity}"))
}

fn find_instruction(
    module: &DreamModule,
    facts: &dreamvm_ir::FunctionFacts,
    predicate: impl Fn(&Instruction) -> bool,
) -> InstructionOffset {
    let range = facts.instruction_range();
    (range.start.index()..range.end.index())
        .map(InstructionOffset::new)
        .find(|offset| predicate(&module.instructions[offset.index()]))
        .expect("instruction must be present in the function range")
}

#[test]
fn factorial_facts_preserve_branches_calls_and_frame_transfers() {
    let module = lower_fixture("factorial");
    let function = named_function(&module, "fact", 1);
    let facts = module.analyze_function(function).expect("fact/1 analyzes");
    assert!(facts.unresolved_outcomes().is_empty());

    let test = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::IsEqExact { .. })
    });
    let test_edges: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == test)
        .collect();
    assert_eq!(test_edges.len(), 2);
    assert!(
        test_edges
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::FallThrough))
    );
    assert!(
        test_edges
            .iter()
            .any(|edge| matches!(edge.kind, ControlFlowEdgeKind::BranchFailure))
    );

    let allocate = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::Allocate {
                stack_need: 1,
                live: 2
            }
        )
    });
    let allocate_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == allocate)
        .expect("allocate has a successor");
    assert_eq!(
        allocate_edge.transfer.frame,
        FrameTransfer::Open { slots: 1 }
    );
    assert_eq!(
        facts
            .instruction(allocate_edge.target.expect("local successor"))
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 1 })
    );

    let call = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Call { arity: 1, .. })
    });
    assert_eq!(
        facts
            .instruction(call)
            .expect("call facts exist")
            .term_uses(),
        &[Register::X(0)]
    );
    let call_return = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == call && matches!(edge.kind, ControlFlowEdgeKind::CallReturn { .. })
        })
        .expect("recursive call has a returning edge");
    assert!(matches!(
        &call_return.kind,
        ControlFlowEdgeKind::CallReturn {
            target: CallTarget::Local {
                label: Label(2),
                arity: 1
            }
        }
    ));
    assert_eq!(call_return.transfer.term_definitions(), &[Register::X(0)]);
    assert_eq!(call_return.transfer.x_clobber, XRegisterClobber::From(0));
    assert_eq!(
        call_return.transfer.float_clobber,
        FloatRegisterClobber::All
    );
    assert_eq!(call_return.transfer.frame, FrameTransfer::Preserve);

    let deallocate = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Deallocate { n: 1 })
    });
    let deallocate_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == deallocate)
        .expect("deallocate has a successor");
    assert_eq!(
        deallocate_edge.transfer.frame,
        FrameTransfer::Close { slots: 1 }
    );
}

#[test]
fn try_fixture_facts_restore_handler_frame_and_exception_registers() {
    let module = lower_fixture("try_catch_test");
    let function = named_function(&module, "safe_divide", 2);
    let facts = module
        .analyze_function(function)
        .expect("safe_divide/2 analyzes");

    let try_install = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Try { y: 0, .. })
    });
    let after_try = facts
        .edges()
        .iter()
        .find(|edge| edge.source == try_install)
        .and_then(|edge| edge.target)
        .expect("try install falls through");
    let installed = facts
        .instruction(after_try)
        .and_then(|instruction| instruction.pre_state())
        .and_then(|state| state.active_handler)
        .expect("try handler is active");
    assert_eq!(installed.kind, HandlerKind::Try);
    assert_eq!(installed.tag, 0);
    assert_eq!(installed.restore_frame, FrameState::Open { slots: 1 });

    let division = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::GcBif2 { .. })
    });
    let exception = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == division
                && matches!(
                    edge.kind,
                    ControlFlowEdgeKind::ExceptionToHandler {
                        kind: HandlerKind::Try
                    }
                )
        })
        .expect("division can transfer to the try handler");
    assert_eq!(
        exception.transfer.term_definitions(),
        &[
            Register::X(0),
            Register::X(1),
            Register::X(2),
            Register::X(3)
        ]
    );
    let FrameTransfer::Restore(restore) = &exception.transfer.frame else {
        panic!("try exception must restore its handler frame");
    };
    assert_eq!(restore.source_slots(), 1);
    assert_eq!(restore.restored_slots(), 1);
    assert_eq!(restore.trimmed_slots(), 0);
    assert_eq!(restore.source_y(0), Some(0));
    assert_eq!(exception.target, Some(installed.target));

    let try_case = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::TryCase { y: 0 })
    });
    let try_case_facts = facts.instruction(try_case).expect("try_case facts exist");
    assert_eq!(try_case_facts.term_uses(), &[Register::X(3)]);
    assert!(try_case_facts.term_definitions().contains(&Register::X(0)));
    let try_case_success = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == try_case && matches!(edge.kind, ControlFlowEdgeKind::FallThrough)
        })
        .expect("try_case falls through after consuming the handler");
    assert_eq!(
        try_case_success.transfer.x_clobber,
        XRegisterClobber::From(3)
    );
}

#[test]
fn nested_handlers_retain_exact_trimmed_restore_mappings_in_execution_ir() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 5,
            live: 0,
        },
        Instruction::Try {
            y: 4,
            fail: Label(3),
        },
        Instruction::Trim {
            words: 1,
            remaining: 4,
        },
        Instruction::Try {
            y: 2,
            fail: Label(2),
        },
        Instruction::Trim {
            words: 1,
            remaining: 3,
        },
        Instruction::Trim {
            words: 1,
            remaining: 2,
        },
        Instruction::Badmatch {
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Label { n: 2 },
        Instruction::TryCase { y: 2 },
        Instruction::Badmatch {
            src: Operand::Register(Register::X(0)),
        },
        Instruction::Label { n: 3 },
        Instruction::TryCase { y: 4 },
        Instruction::Deallocate { n: 5 },
        Instruction::Return,
    ];
    let module =
        single_function_module("restore_shape", 0, instructions, &[(1, 0), (2, 8), (3, 11)]);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("nested trimmed handlers analyze");
    let restores = facts
        .edges()
        .iter()
        .filter_map(|edge| match &edge.transfer.frame {
            FrameTransfer::Restore(mapping) => Some((edge.source, edge.target, *mapping)),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(restores.len(), 2);

    let inner = restores
        .iter()
        .find(|(source, _, _)| source.index() == 7)
        .expect("inner exception restore");
    assert_eq!(inner.1, Some(InstructionOffset::new(8)));
    assert_eq!(inner.2.source_slots(), 2);
    assert_eq!(inner.2.restored_slots(), 4);
    assert_eq!(inner.2.trimmed_slots(), 2);
    assert_eq!(inner.2.source_y(1), None);
    assert_eq!(inner.2.source_y(2), Some(0));
    assert_eq!(inner.2.source_y(3), Some(1));
    assert_eq!(inner.2.source_y(4), None);

    let outer = restores
        .iter()
        .find(|(source, _, _)| source.index() == 10)
        .expect("outer exception restore");
    assert_eq!(outer.1, Some(InstructionOffset::new(11)));
    assert_eq!(outer.2.source_slots(), 4);
    assert_eq!(outer.2.restored_slots(), 5);
    assert_eq!(outer.2.trimmed_slots(), 1);

    let execution = facts.compiler_execution_ir();
    for (source, target, mapping) in restores {
        let action = execution
            .instruction(source)
            .expect("projected source instruction")
            .actions()
            .iter()
            .find(|action| matches!(&action.transfer.frame, FrameTransfer::Restore(_)))
            .expect("projected restore action");
        assert_eq!(action.source.function(), facts.source);
        assert_eq!(action.source.offset(), source);
        assert_eq!(action.target.map(|target| target.offset()), target);
        assert_eq!(action.transfer.frame, FrameTransfer::Restore(mapping));
    }
}

#[test]
fn catch_end_fixture_reports_collector_safe_conditional_sparse_statepoints() {
    let module = lower_fixture("try_catch_test");
    let function = named_function(&module, "catch_throw", 1);
    let facts = module
        .analyze_function(function)
        .expect("catch_throw/1 analyzes");
    let catch_end = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::CatchEnd { .. })
    });
    let catch_end_facts = facts.instruction(catch_end).expect("catch_end facts exist");
    let y = match module.instructions[catch_end.index()] {
        Instruction::CatchEnd { y } => y,
        _ => unreachable!("find_instruction returned catch_end"),
    };

    assert_eq!(
        catch_end_facts.effects(),
        &[
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::Handler(HandlerEffect::Consume {
                    kind: HandlerKind::Catch,
                    tag: y,
                }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Stacktrace),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: None }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndStacktrace,
                kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Stacktrace)),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndExitTuple,
                kind: SemanticEffectKind::Heap(HeapEffect::Ensure { words: Some(3) }),
            },
            SemanticEffect {
                subsite: InstructionSubsite::CatchEndExitTuple,
                kind: SemanticEffectKind::Heap(HeapEffect::Consume(HeapValueKind::Tuple)),
            },
        ]
    );
    assert_eq!(
        catch_end_facts.liveness_inputs(),
        &[
            LivenessInput {
                subsite: InstructionSubsite::CatchEndStacktrace,
                reason: StatepointReason::OpaqueRuntime,
                roots: StatepointRoots::Exact(vec![Register::X(1), Register::X(2)]),
            },
            LivenessInput {
                subsite: InstructionSubsite::CatchEndExitTuple,
                reason: StatepointReason::GarbageCollection,
                roots: StatepointRoots::Exact(vec![Register::X(1)]),
            },
        ]
    );

    let instruction_pre_state = catch_end_facts
        .pre_state()
        .copied()
        .expect("catch_end is reachable");
    assert!(instruction_pre_state.active_handler.is_some());
    let expected_subsites = [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ];
    assert_eq!(
        catch_end_facts.internal_subsites().len(),
        expected_subsites.len()
    );
    for (site, subsite) in catch_end_facts
        .internal_subsites()
        .iter()
        .zip(expected_subsites)
    {
        assert_eq!(site.site().offset(), catch_end);
        assert_eq!(site.site().subsite(), subsite);
        assert_eq!(site.pre_state(), instruction_pre_state);
        assert_eq!(site.actions().len(), 1);
        assert_eq!(site.actions()[0].source, site.site());
        assert_eq!(
            site.actions()[0].target.map(|target| target.offset()),
            Some(InstructionOffset::new(catch_end.index() + 1))
        );
        assert!(matches!(
            site.actions()[0].kind,
            ControlFlowEdgeKind::FallThrough
        ));
        assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite: actual,
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            } if *instruction == catch_end && *actual == subsite
        )));
    }
}

#[test]
fn nested_catch_end_subsites_stay_unavailable_without_y_initialization_facts() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 3,
            live: 2,
        },
        Instruction::Catch {
            y: 0,
            fail: Label(2),
        },
        Instruction::Catch {
            y: 1,
            fail: Label(3),
        },
        Instruction::Send,
        Instruction::Label { n: 3 },
        Instruction::CatchEnd { y: 1 },
        Instruction::Label { n: 2 },
        Instruction::CatchEnd { y: 0 },
        Instruction::Deallocate { n: 3 },
        Instruction::Return,
    ];
    let module = single_function_module(
        "nested_catch_sites",
        2,
        instructions,
        &[(1, 0), (2, 7), (3, 5)],
    );
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("nested catches analyze");
    let inner_offset = InstructionOffset::new(6);
    let inner = facts
        .instruction(inner_offset)
        .expect("inner catch_end facts");
    let instruction_handler = inner
        .pre_state()
        .and_then(|state| state.active_handler)
        .expect("inner handler active at instruction entry");
    assert_eq!(instruction_handler.tag, 1);

    assert!(inner.internal_subsites().is_empty());
    for subsite in [
        InstructionSubsite::CatchEndStacktrace,
        InstructionSubsite::CatchEndExitTuple,
    ] {
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite: actual,
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            } if *instruction == inner_offset && *actual == subsite
        )));
    }
}

#[test]
fn receive_facts_distinguish_message_and_timeout_resume_edges() {
    let module = lower_fixture("wait_timeout_test");
    let function = named_function(&module, "block", 0);
    let facts = module.analyze_function(function).expect("block/0 analyzes");
    let wait = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::WaitTimeout { .. })
    });
    assert_eq!(
        facts
            .instruction(wait)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 0 })
    );
    let edges: Vec<_> = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == wait)
        .collect();
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().any(|edge| matches!(
        edge.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::Message
        }
    )));
    assert!(edges.iter().any(|edge| matches!(
        edge.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::Timeout
        }
    )));
    for edge in edges {
        assert_eq!(edge.transfer.x_clobber, XRegisterClobber::From(0));
        assert_eq!(edge.transfer.float_clobber, FloatRegisterClobber::All);
        assert_eq!(edge.transfer.frame, FrameTransfer::Preserve);
    }
    let wait_facts = facts.instruction(wait).expect("wait facts exist");
    assert!(
        wait_facts
            .effects()
            .iter()
            .any(|effect| matches!(effect.kind, SemanticEffectKind::Suspend))
    );
    assert_eq!(
        wait_facts.liveness_inputs(),
        &[LivenessInput {
            subsite: InstructionSubsite::Instruction,
            reason: StatepointReason::Suspension,
            roots: StatepointRoots::BackendDataflow,
        }]
    );
}

#[test]
fn compiler_execution_ir_preserves_commit_actions_and_provenance() {
    let module = lower_fixture("trace_events");
    let function = named_function(&module, "send_msg", 2);
    let facts = module
        .analyze_function(function)
        .expect("send_msg/2 analyzes");
    let execution = facts.compiler_execution_ir();

    assert_eq!(execution.source, facts.source);
    assert_eq!(execution.instruction_range(), facts.instruction_range());
    assert_eq!(execution.instructions().len(), facts.instructions().len());
    assert_eq!(execution.unresolved_outcomes(), facts.unresolved_outcomes());

    let send = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Send)
    });
    let instruction = execution
        .instruction(send)
        .expect("send compiler node exists");
    assert_eq!(instruction.source.function, facts.source);
    assert_eq!(instruction.source.offset, send);
    assert_eq!(
        instruction.effects(),
        &[
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::RuntimeCall(RuntimeCallKind::Send),
            },
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::SendCommit,
            },
            SemanticEffect {
                subsite: InstructionSubsite::Instruction,
                kind: SemanticEffectKind::Raise(RaiseEffect::May),
            },
        ]
    );
    assert_eq!(instruction.statepoints().len(), 1);
    let statepoint = &instruction.statepoints()[0];
    assert_eq!(statepoint.source, instruction.source);
    assert_eq!(statepoint.subsite, InstructionSubsite::Instruction);
    assert_eq!(statepoint.reason, StatepointReason::SendCommit);
    assert_eq!(statepoint.roots, StatepointRoots::BackendDataflow);
    assert!(instruction.actions().iter().any(|action| matches!(
        action.kind,
        ControlFlowEdgeKind::Resume {
            kind: ResumeKind::RuntimeCompletion
        }
    )));
    assert!(
        instruction
            .actions()
            .iter()
            .any(|action| matches!(action.kind, ControlFlowEdgeKind::ExceptionEscape))
    );
    for action in instruction.actions() {
        assert_eq!(action.source.source(), instruction.source);
        if let Some(target) = action.target {
            assert_eq!(target.function(), facts.source);
        }
    }

    let receive_function = named_function(&module, "recv_one", 0);
    let receive_facts = module
        .analyze_function(receive_function)
        .expect("recv_one/0 analyzes");
    let receive_execution = receive_facts.compiler_execution_ir();
    let remove_message = find_instruction(&module, &receive_facts, |instruction| {
        matches!(instruction, Instruction::RemoveMessage)
    });
    let remove_message = receive_execution
        .instruction(remove_message)
        .expect("remove_message compiler node exists");
    assert_eq!(
        remove_message.effects(),
        &[SemanticEffect {
            subsite: InstructionSubsite::Instruction,
            kind: SemanticEffectKind::Mailbox(MailboxEffect::Commit),
        }]
    );
    assert_eq!(remove_message.statepoints().len(), 1);
    assert_eq!(
        remove_message.statepoints()[0].reason,
        StatepointReason::MailboxCommit
    );
    assert_eq!(
        remove_message.statepoints()[0].source,
        remove_message.source
    );
}

#[test]
fn fused_fun_tail_call_leaves_residual_instructions_unreachable() {
    let module = lower_fixture("fun_call_test");
    let function = named_function(&module, "compose", 2);
    let facts = module
        .analyze_function(function)
        .expect("compose/2 analyzes");
    let tail = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::CallFunLast {
                arity: 1,
                dealloc: 0
            }
        )
    });
    let tail_edge = facts
        .edges()
        .iter()
        .find(|edge| edge.source == tail)
        .expect("fused fun tail call exits");
    assert!(matches!(
        tail_edge.kind,
        ControlFlowEdgeKind::TailTransfer {
            target: CallTarget::Fun { arity: 1 }
        }
    ));
    assert_eq!(tail_edge.transfer.frame, FrameTransfer::Close { slots: 0 });
    for offset in [tail.index() + 1, tail.index() + 2] {
        assert!(matches!(
            facts
                .instruction(InstructionOffset::new(offset))
                .expect("residual stays in the canonical range")
                .reachability,
            InstructionReachability::Unreachable
        ));
    }
}

#[test]
fn reds_facts_track_trimmed_frames_calls_and_final_deallocation() {
    let module = lower_fixture("bif_reduction_cost");
    let function = named_function(&module, "reds", 1);
    let facts = module.analyze_function(function).expect("reds/1 analyzes");
    assert!(facts.unresolved_outcomes().is_empty());

    let range = facts.instruction_range();
    let trims: Vec<_> = (range.start.index()..range.end.index())
        .map(InstructionOffset::new)
        .filter(|offset| {
            matches!(
                module.instructions[offset.index()],
                Instruction::Trim { .. }
            )
        })
        .collect();
    assert_eq!(trims.len(), 2);
    assert_eq!(
        facts
            .instruction(trims[0])
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 3 })
    );
    assert_eq!(
        facts
            .edges()
            .iter()
            .find(|edge| edge.source == trims[0])
            .expect("first trim falls through")
            .transfer
            .frame,
        FrameTransfer::Trim {
            words: 1,
            remaining: 2
        }
    );
    assert_eq!(
        facts
            .instruction(trims[1])
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 2 })
    );

    let fun_call = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::CallFun2 { arity: 0, .. })
    });
    let fun_return = facts
        .edges()
        .iter()
        .find(|edge| {
            edge.source == fun_call
                && matches!(
                    edge.kind,
                    ControlFlowEdgeKind::CallReturn {
                        target: CallTarget::Fun { arity: 0 }
                    }
                )
        })
        .expect("fun call returns inside reds/1");
    assert_eq!(fun_return.transfer.x_clobber, XRegisterClobber::From(0));
    assert_eq!(fun_return.transfer.frame, FrameTransfer::Preserve);

    let subtract = find_instruction(&module, &facts, |instruction| {
        matches!(
            instruction,
            Instruction::GcBif2 {
                live: 2,
                fail: Label::NO_FAIL,
                ..
            }
        )
    });
    assert_eq!(
        facts
            .instruction(subtract)
            .expect("subtract facts exist")
            .liveness_inputs(),
        &[LivenessInput {
            subsite: InstructionSubsite::Instruction,
            reason: StatepointReason::OpaqueRuntime,
            roots: StatepointRoots::LiveXPrefix(2),
        }]
    );

    let deallocate = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::Deallocate { n: 1 })
    });
    assert_eq!(
        facts
            .instruction(deallocate)
            .and_then(|instruction| instruction.pre_state())
            .map(|state| state.frame),
        Some(FrameState::Open { slots: 1 })
    );
}

#[test]
fn bs_match_retains_command_liveness_but_withholds_unproved_actions() {
    let module = lower_fixture("bin_match");
    let function = named_function(&module, "parse_header", 1);
    let facts = module
        .analyze_function(function)
        .expect("parse_header/1 analyzes");
    let bit_match = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::BsMatch { .. })
    });
    let instruction = facts.instruction(bit_match).expect("bs_match facts exist");
    let observed: Vec<_> = instruction
        .liveness_inputs()
        .iter()
        .map(|input| (input.subsite, input.roots.clone()))
        .collect();
    assert_eq!(
        observed,
        [
            (
                InstructionSubsite::BsMatchCommand(1),
                StatepointRoots::LiveXPrefix(1)
            ),
            (
                InstructionSubsite::BsMatchCommand(2),
                StatepointRoots::LiveXPrefix(2)
            ),
            (
                InstructionSubsite::BsMatchCommand(3),
                StatepointRoots::LiveXPrefix(3)
            ),
        ]
    );
    let heap_subsites: Vec<_> = instruction
        .effects()
        .iter()
        .filter_map(|effect| {
            matches!(
                effect.kind,
                SemanticEffectKind::Heap(HeapEffect::Ensure { .. })
            )
            .then_some(effect.subsite)
        })
        .collect();
    assert_eq!(
        heap_subsites,
        [
            InstructionSubsite::BsMatchCommand(1),
            InstructionSubsite::BsMatchCommand(2),
            InstructionSubsite::BsMatchCommand(3),
        ]
    );

    assert!(instruction.internal_subsites().is_empty());
    for (command, live) in [(1, 1), (2, 2), (3, 3)] {
        for gap in [
            InternalSiteProofGap::MatchContextTypeUnavailable,
            InternalSiteProofGap::WholeFrameYInitializationUnavailable,
        ] {
            assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
                proof,
                UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                    instruction,
                    command: actual,
                    gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                    ..
                } if *instruction == bit_match && *actual == command && *actual_gap == gap
            )));
        }
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction,
                command: actual,
                gap: BsMatchProofGap::LivePrefixInitializationUnproven { live: actual_live },
                ..
            } if *instruction == bit_match && *actual == command && *actual_live == live
        )));
    }
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            gap: BsMatchProofGap::PriorCommandUnresolved { .. },
            ..
        }
    )));
}

#[test]
fn compiler_execution_ir_keeps_unproved_command_statepoints_logical() {
    let module = lower_fixture("bin_match");
    let function = named_function(&module, "parse_header", 1);
    let facts = module
        .analyze_function(function)
        .expect("parse_header/1 analyzes");
    let execution = facts.compiler_execution_ir();
    let bit_match = find_instruction(&module, &facts, |instruction| {
        matches!(instruction, Instruction::BsMatch { .. })
    });
    let instruction = execution
        .instruction(bit_match)
        .expect("bs_match compiler node exists");

    let observed: Vec<_> = instruction
        .statepoints()
        .iter()
        .map(|statepoint| {
            assert_eq!(statepoint.source, instruction.source);
            assert_eq!(statepoint.reason, StatepointReason::GarbageCollection);
            assert!(instruction.statepoint_facts(statepoint).is_none());
            (statepoint.subsite, statepoint.roots.clone())
        })
        .collect();
    assert_eq!(
        observed,
        [
            (
                InstructionSubsite::BsMatchCommand(1),
                StatepointRoots::LiveXPrefix(1)
            ),
            (
                InstructionSubsite::BsMatchCommand(2),
                StatepointRoots::LiveXPrefix(2)
            ),
            (
                InstructionSubsite::BsMatchCommand(3),
                StatepointRoots::LiveXPrefix(3)
            ),
        ]
    );
    let effects: Vec<_> = instruction
        .effects()
        .iter()
        .filter_map(|effect| {
            matches!(
                effect.kind,
                SemanticEffectKind::Heap(HeapEffect::Ensure { .. })
            )
            .then_some(effect.subsite)
        })
        .collect();
    assert_eq!(
        effects,
        observed
            .iter()
            .map(|(subsite, _)| *subsite)
            .collect::<Vec<_>>()
    );
}

fn constructed_bs_match_module_with_context(
    name: &str,
    ctx: Operand,
    commands: Vec<BsMatchCommand>,
) -> DreamModule {
    single_function_module(
        name,
        1,
        vec![
            Instruction::Label { n: 1 },
            Instruction::BsMatch {
                fail: Label(2),
                ctx,
                commands,
            },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Return,
        ],
        &[(1, 0), (2, 3)],
    )
}

fn constructed_bs_match_module(name: &str, commands: Vec<BsMatchCommand>) -> DreamModule {
    constructed_bs_match_module_with_context(name, Operand::Register(Register::X(0)), commands)
}

fn assert_bs_match_site_is_unresolved(
    module: &DreamModule,
    expected_remaining: BsMatchRemainingProof,
    expected_gap: BsMatchProofGap,
) {
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("malformed command sequence remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction,
            remaining,
            gap,
            ..
        } if *instruction == InstructionOffset::new(1)
            && *remaining == expected_remaining
            && *gap == expected_gap
    )));
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("constructed bs_match facts");
    assert!(instruction.internal_subsites().is_empty());
    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("constructed compiler node");
    assert_eq!(node.statepoints().len(), 1);
    assert!(node.statepoint_facts(&node.statepoints()[0]).is_none());
}

#[test]
fn bs_match_replay_subtracts_encoded_size_not_runtime_field_width() {
    // Unit-level semantic replay deliberately covers a valid command shape
    // independently of the current compiler's normalization choices. OTP 29's
    // integer/binary `validate_bs_match/5` clause passes encoded `Size`, not
    // `Size * Unit`, to `consume_bits/3`.
    let integer = constructed_bs_match_module(
        "encoded_integer_size",
        vec![
            BsMatchCommand::EnsureAtLeast { size: 8, unit: 1 },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 2,
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    let facts = integer
        .analyze_function(&integer.functions[0])
        .expect("constructed integer command shape analyzes");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::InsufficientEnsuredBits { .. },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(8),
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::MatchContextTypeUnavailable,
            },
            ..
        }
    )));

    let binary = constructed_bs_match_module(
        "encoded_binary_size",
        vec![
            BsMatchCommand::EnsureExactly { stride: 7 },
            BsMatchCommand::Binary {
                live: 0,
                flags: BsFieldFlags::default(),
                size: Some(1),
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    let facts = binary
        .analyze_function(&binary.functions[0])
        .expect("fixed binary command shape analyzes");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::InsufficientEnsuredBits { .. },
            ..
        }
    )));

    let insufficient = constructed_bs_match_module(
        "insufficient_encoded_size",
        vec![
            BsMatchCommand::EnsureExactly { stride: 1 },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 2,
                unit: 8,
                dst: Register::X(1),
            },
        ],
    );
    assert_bs_match_site_is_unresolved(
        &insufficient,
        BsMatchRemainingProof::Ensured(1),
        BsMatchProofGap::InsufficientEnsuredBits { required: 2 },
    );

    let variable_binary = constructed_bs_match_module(
        "variable_binary_site",
        vec![BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: None,
            unit: 8,
            dst: Register::X(1),
        }],
    );
    assert_bs_match_site_is_unresolved(
        &variable_binary,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::VariableBinarySize,
    );
}

#[test]
fn get_tail_resets_the_ensured_budget_before_a_consuming_suffix() {
    let get_tail = constructed_bs_match_module(
        "get_tail_resets_ensure",
        vec![
            BsMatchCommand::EnsureExactly { stride: 8 },
            BsMatchCommand::GetTail {
                live: 1,
                unit: 8,
                dst: Register::X(1),
            },
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 1,
                unit: 8,
                dst: Register::X(2),
            },
        ],
    );
    let facts = get_tail
        .analyze_function(&get_tail.functions[0])
        .expect("the invalid suffix remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction,
            command: 2,
            remaining: BsMatchRemainingProof::Ensured(0),
            gap: BsMatchProofGap::InsufficientEnsuredBits { required: 1 },
        } if *instruction == InstructionOffset::new(1)
    )));
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("constructed bs_match facts");
    assert!(instruction.internal_subsites().is_empty());
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::MatchContextTailUnitUnavailable,
            },
            ..
        }
    )));
    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("constructed compiler node");
    assert!(node.statepoint_facts(&node.statepoints()[0]).is_none());
    assert!(node.statepoint_facts(&node.statepoints()[1]).is_none());
}

#[test]
fn bs_match_verify_live_replays_bounds_and_initialized_prefix_proof() {
    for (name, live, expected_gap) in [
        (
            "unproved_live_one",
            1,
            BsMatchProofGap::LivePrefixInitializationUnproven { live: 1 },
        ),
        (
            "unproved_live_limit",
            1023,
            BsMatchProofGap::LivePrefixInitializationUnproven { live: 1023 },
        ),
        (
            "invalid_live_above_limit",
            1024,
            BsMatchProofGap::InvalidLiveCount { live: 1024 },
        ),
    ] {
        let module = constructed_bs_match_module_with_context(
            name,
            Operand::Register(Register::X(0)),
            vec![
                BsMatchCommand::EnsureExactly { stride: 0 },
                BsMatchCommand::GetTail {
                    live,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        assert_bs_match_site_is_unresolved(
            &module,
            BsMatchRemainingProof::Ensured(0),
            expected_gap,
        );
    }

    let zero = constructed_bs_match_module_with_context(
        "context_outside_zero_live",
        Operand::Register(Register::X(0)),
        vec![
            BsMatchCommand::EnsureExactly { stride: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    assert_bs_match_site_is_unresolved(
        &zero,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::ContextOutsideLivePrefix {
            context: 0,
            live: 0,
        },
    );
}

#[test]
fn bs_match_literal_and_y_contexts_do_not_invent_outer_type_proof() {
    let literal = constructed_bs_match_module_with_context(
        "literal_match_context",
        Operand::Literal(Box::new(ModuleValue::Nil)),
        vec![BsMatchCommand::GetTail {
            live: 0,
            unit: 1,
            dst: Register::X(0),
        }],
    );
    assert_bs_match_site_is_unresolved(
        &literal,
        BsMatchRemainingProof::Ensured(0),
        BsMatchProofGap::SitePrerequisite {
            gap: InternalSiteProofGap::InvalidMatchContextOperand,
        },
    );

    let (atom_image, loci) = test_atom_image(&["y_match_context", "run"]);
    let module_name = loci[0];
    let function_name = loci[1];
    let mut labels = dreamvm_ir::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 6);
    let y_context = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![dreamvm_ir::FunctionIr {
            name: function_name,
            arity: 1,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::Allocate {
                stack_need: 1,
                live: 1,
            },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::Y(0),
            },
            Instruction::BsMatch {
                fail: Label(2),
                ctx: Operand::Register(Register::Y(0)),
                commands: vec![BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                }],
            },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Deallocate { n: 1 },
            Instruction::Return,
        ],
        labels,
    );
    let facts = y_context
        .analyze_function(&y_context.functions[0])
        .expect("structurally valid Y context remains fail-closed");
    let instruction = InstructionOffset::new(3);
    for gap in [
        InternalSiteProofGap::MatchContextTypeUnavailable,
        InternalSiteProofGap::MatchContextTailUnitUnavailable,
        InternalSiteProofGap::WholeFrameYInitializationUnavailable,
    ] {
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                instruction: actual_instruction,
                command: 0,
                gap: BsMatchProofGap::SitePrerequisite { gap: actual_gap },
                ..
            } if *actual_instruction == instruction && *actual_gap == gap
        )));
    }
    assert!(
        facts
            .instruction(instruction)
            .expect("Y-context bs_match facts")
            .internal_subsites()
            .is_empty()
    );
}

#[test]
fn bs_match_rejects_invalid_ensure_units_and_eq_widths() {
    let invalid_unit = constructed_bs_match_module(
        "invalid_ensure_unit",
        vec![
            BsMatchCommand::EnsureAtLeast { size: 8, unit: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    let facts = invalid_unit
        .analyze_function(&invalid_unit.functions[0])
        .expect("zero ensure unit remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 0,
            gap: BsMatchProofGap::InvalidEnsureUnit { unit: 0 },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            gap: BsMatchProofGap::PriorCommandUnresolved { command: 0 },
            ..
        }
    )));

    for unit in [1, 257, u32::MAX] {
        let module = constructed_bs_match_module(
            "positive_ensure_unit",
            vec![
                BsMatchCommand::EnsureAtLeast { size: 0, unit },
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("every positive command-validator unit analyzes");
        assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                gap: BsMatchProofGap::InvalidEnsureUnit { .. }
                    | BsMatchProofGap::PriorCommandUnresolved { .. },
                ..
            }
        )));
    }

    let invalid_eq = constructed_bs_match_module(
        "invalid_eq_width",
        vec![
            BsMatchCommand::EnsureExactly { stride: 65 },
            BsMatchCommand::Eq { bits: 65, value: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: 1,
                dst: Register::X(0),
            },
        ],
    );
    let facts = invalid_eq
        .analyze_function(&invalid_eq.functions[0])
        .expect("invalid equality width remains analyzable and fail-closed");
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(65),
            gap: BsMatchProofGap::InvalidEqWidth { bits: 65 },
            ..
        }
    )));
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            command: 2,
            gap: BsMatchProofGap::PriorCommandUnresolved { command: 1 },
            ..
        }
    )));

    let valid_eq = constructed_bs_match_module(
        "valid_eq_width_limit",
        vec![
            BsMatchCommand::EnsureExactly { stride: 64 },
            BsMatchCommand::Eq { bits: 64, value: 0 },
            BsMatchCommand::GetTail {
                live: 0,
                unit: u32::MAX,
                dst: Register::X(0),
            },
        ],
    );
    let facts = valid_eq
        .analyze_function(&valid_eq.functions[0])
        .expect("64-bit equality width is valid");
    assert!(!facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            gap: BsMatchProofGap::InvalidEqWidth { .. }
                | BsMatchProofGap::PriorCommandUnresolved { .. },
            ..
        }
    )));
    assert!(
        facts
            .instruction(InstructionOffset::new(1))
            .expect("bs_match facts")
            .internal_subsites()
            .is_empty()
    );
}

#[test]
fn every_invalid_bs_match_command_poisons_the_suffix() {
    let malformed = vec![
        BsMatchCommand::EnsureAtLeast { size: 0, unit: 0 },
        BsMatchCommand::Eq { bits: 65, value: 0 },
        BsMatchCommand::Eq { bits: 1, value: 0 },
        BsMatchCommand::Skip { stride: 1 },
        BsMatchCommand::Integer {
            live: 0,
            flags: BsFieldFlags::default(),
            size: 1,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: Some(1),
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Binary {
            live: 0,
            flags: BsFieldFlags::default(),
            size: None,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::GetTail {
            live: 0,
            unit: 1,
            dst: Register::X(0),
        },
        BsMatchCommand::Utf8 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
        BsMatchCommand::Utf16 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
        BsMatchCommand::Utf32 {
            live: 0,
            flags: BsFieldFlags::default(),
            dst: Register::X(0),
        },
    ];

    for (case, malformed) in malformed.into_iter().enumerate() {
        let module = constructed_bs_match_module(
            &format!("poisoned_bs_match_suffix_{case}"),
            vec![
                malformed,
                BsMatchCommand::EnsureExactly { stride: 0 },
                BsMatchCommand::GetTail {
                    live: 0,
                    unit: 1,
                    dst: Register::X(0),
                },
            ],
        );
        let facts = module
            .analyze_function(&module.functions[0])
            .expect("malformed command suffix remains analyzable and fail-closed");
        assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
            proof,
            UnresolvedOutcomeProof::UnprovenBsMatchCommand {
                command: 2,
                gap: BsMatchProofGap::PriorCommandUnresolved { command: 0 },
                ..
            }
        )));
        assert!(
            facts
                .instruction(InstructionOffset::new(1))
                .expect("constructed bs_match facts")
                .internal_subsites()
                .is_empty()
        );
    }
}

#[test]
fn never_matches_has_only_a_failure_edge_and_hides_its_suffix() {
    let instruction = Instruction::BsMatch {
        fail: Label(2),
        ctx: Operand::Register(Register::X(0)),
        commands: vec![
            BsMatchCommand::Integer {
                live: 0,
                flags: BsFieldFlags::default(),
                size: 1,
                unit: 1,
                dst: Register::X(1),
            },
            BsMatchCommand::NeverMatches,
            BsMatchCommand::GetTail {
                live: 7,
                unit: 1,
                dst: Register::X(2),
            },
        ],
    };
    let module = constructed_bs_match_module(
        "never_matches_suffix",
        match &instruction {
            Instruction::BsMatch { commands, .. } => commands.clone(),
            _ => unreachable!(),
        },
    );
    assert_eq!(module.instructions[1].flow(), InstructionFlow::Jump);

    let mut definitions = Vec::new();
    module.instructions[1].visit_term_register_defs(&mut |register| definitions.push(register));
    assert!(
        definitions.is_empty(),
        "a failed command list commits neither prefix nor suffix bindings"
    );

    let facts = module
        .analyze_function(&module.functions[0])
        .expect("unconditional bs_match failure remains structurally analyzable");
    let source = InstructionOffset::new(1);
    let edges = facts
        .edges()
        .iter()
        .filter(|edge| edge.source == source)
        .collect::<Vec<_>>();
    assert_eq!(edges.len(), 1);
    assert!(matches!(edges[0].kind, ControlFlowEdgeKind::BranchFailure));
    assert_eq!(edges[0].target, Some(InstructionOffset::new(3)));
    assert!(matches!(
        facts
            .instruction(InstructionOffset::new(2))
            .expect("fall-through residual remains in the canonical range")
            .reachability,
        InstructionReachability::Unreachable
    ));

    let command_facts = facts.instruction(source).expect("bs_match facts");
    assert_eq!(command_facts.liveness_inputs().len(), 1);
    assert_eq!(
        command_facts.liveness_inputs()[0].subsite,
        InstructionSubsite::BsMatchCommand(0)
    );
    assert!(facts.unresolved_outcomes().iter().all(|proof| !matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand { command: 2, .. }
    )));
}

#[test]
fn folded_utf_bs_match_subsite_remains_an_unresolved_native_proof() {
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::BsMatch {
            fail: Label(2),
            ctx: Operand::Register(Register::X(0)),
            commands: vec![BsMatchCommand::Utf8 {
                live: 1,
                flags: BsFieldFlags::default(),
                dst: Register::X(1),
            }],
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Return,
    ];
    let module = single_function_module("folded_utf_site", 1, instructions, &[(1, 0), (2, 3)]);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("forward-looking command stays analyzable but unresolved");
    assert_eq!(
        facts.unresolved_outcomes(),
        &[UnresolvedOutcomeProof::FoldedBsMatchUtfCommand {
            instruction: InstructionOffset::new(1),
            command: 0,
        }]
    );
    let instruction = facts
        .instruction(InstructionOffset::new(1))
        .expect("bs_match facts");
    assert!(instruction.internal_subsites().is_empty());

    let execution = facts.compiler_execution_ir();
    let node = execution
        .instruction(InstructionOffset::new(1))
        .expect("compiler bs_match node");
    let statepoint = &node.statepoints()[0];
    assert_eq!(statepoint.subsite, InstructionSubsite::BsMatchCommand(0));
    assert!(node.statepoint_facts(statepoint).is_none());
}
