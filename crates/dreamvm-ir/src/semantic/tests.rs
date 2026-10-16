use std::cell::Cell;

use erly_symbols::Atom;

use super::*;
use crate::{BsMatchCommand, DreamModule, FunctionIr, Instruction, Label, Operand, Register};

use super::collector_safety::{
    CollectorSafetyKnown, CollectorSafetyState, CollectorSafetyWorkspace, ExceptionMarker, bit,
    collector_safety_entry_state, collector_safety_is_needed, consume_collector_safety_work,
    merge_collector_safety_state, set_collector_register_safe, transfer_collector_safety,
};
use super::subsites::internal_subsite_facts;
use super::transfers::{empty_transfer, success_transfer};
use super::types::{
    AnalysisError, ControlFlowEdge, ControlFlowEdgeKind, FloatRegisterClobber, FrameRestore,
    FrameTransfer, HandlerKind, InstructionOffset, InstructionSite, InstructionSubsite,
    InternalSiteProofGap, LogicalRegisterTransfer, UnresolvedOutcomeProof, XRegisterClobber,
};
use super::visitors::{TimeoutOutcomes, timeout_can_raise, timeout_outcomes};

fn literal_int(value: i64) -> Operand {
    Operand::Literal(Box::new(crate::ModuleValue::Small(value)))
}

#[test]
fn receive_timeout_literal_outcomes_share_the_runtime_bound() {
    let maximum = crate::MAX_RECEIVE_TIMEOUT_MS as i64;
    assert_eq!(
        timeout_outcomes(None, &literal_int(maximum)),
        TimeoutOutcomes::MessageAndTimeout
    );
    assert!(!timeout_can_raise(None, &literal_int(maximum)));

    let above = literal_int(maximum + 1);
    assert_eq!(
        timeout_outcomes(None, &above),
        TimeoutOutcomes::MessageAndException
    );
    assert!(timeout_can_raise(None, &above));
}

fn catch_end_module(initialize_frame: bool, may_raise: bool) -> (DreamModule, usize) {
    let module_atom = Atom::from_utf8(b"catch_end_facts").unwrap();
    let function_atom = Atom::from_utf8(b"run").unwrap();
    let atom_image =
        crate::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .unwrap();
    let module_name = atom_image.locus_of(&module_atom).unwrap();
    let function_name = atom_image.locus_of(&function_atom).unwrap();
    let mut labels = crate::LabelOffsets::new();
    labels.insert(Label(1), 0);
    let mut instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 2,
            live: 0,
        },
    ];
    if initialize_frame {
        instructions.push(Instruction::InitYregs { regs: vec![1] });
    }
    instructions.push(Instruction::Catch {
        y: 0,
        fail: Label(2),
    });
    if may_raise {
        instructions.push(Instruction::Send);
    }
    instructions.push(Instruction::Jump { label: Label(3) });
    let handler = instructions.len();
    labels.insert(Label(2), handler);
    instructions.push(Instruction::Label { n: 2 });
    instructions.push(Instruction::Jump { label: Label(3) });
    let catch_end = instructions.len();
    labels.insert(Label(3), catch_end);
    instructions.push(Instruction::Label { n: 3 });
    instructions.push(Instruction::CatchEnd { y: 0 });
    instructions.push(Instruction::Deallocate { n: 2 });
    instructions.push(Instruction::Return);
    let catch_end = catch_end + 1;
    (
        DreamModule::with_defaults(
            atom_image,
            module_name,
            vec![FunctionIr {
                name: function_name,
                arity: 2,
                entry: Label(1),
            }],
            instructions,
            labels,
        ),
        catch_end,
    )
}

#[test]
fn catch_end_sites_require_exception_path_frame_safety() {
    let (module, catch_end) = catch_end_module(true, true);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("initialized exception path is analyzable");
    let instruction = facts
        .instruction(InstructionOffset::new(catch_end))
        .expect("catch_end remains in the canonical range");
    assert_eq!(instruction.internal_subsites().len(), 2);
    assert_eq!(
        instruction.internal_subsites()[0].site().subsite(),
        InstructionSubsite::CatchEndStacktrace
    );
    assert_eq!(
        instruction.internal_subsites()[1].site().subsite(),
        InstructionSubsite::CatchEndExitTuple
    );
    for subsite in instruction.internal_subsites() {
        assert_eq!(subsite.actions().len(), 1);
        assert_eq!(subsite.actions()[0].source, subsite.site());
        assert_eq!(
            subsite.actions()[0].target.map(InstructionSite::offset),
            Some(InstructionOffset::new(catch_end + 1))
        );
    }
    assert!(!facts.unresolved_outcomes().iter().any(|proof| {
        matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite:
                    InstructionSubsite::CatchEndStacktrace
                    | InstructionSubsite::CatchEndExitTuple,
                ..
            } if *instruction == InstructionOffset::new(catch_end)
        )
    }));
}

#[test]
fn catch_end_without_an_exception_path_has_no_internal_sites() {
    let (module, catch_end) = catch_end_module(true, false);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("normal catch path is analyzable");
    let instruction = facts
        .instruction(InstructionOffset::new(catch_end))
        .expect("catch_end remains in the canonical range");
    assert!(instruction.internal_subsites().is_empty());
    assert!(!facts.unresolved_outcomes().iter().any(|proof| {
        matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite:
                    InstructionSubsite::CatchEndStacktrace
                    | InstructionSubsite::CatchEndExitTuple,
                ..
            } if *instruction == InstructionOffset::new(catch_end)
        )
    }));
}

#[test]
fn catch_end_rejects_an_exception_path_with_an_uninitialized_y_slot() {
    let (module, catch_end) = catch_end_module(false, true);
    let facts = module
        .analyze_function(&module.functions[0])
        .expect("uninitialized frame remains structurally analyzable");
    let instruction = facts
        .instruction(InstructionOffset::new(catch_end))
        .expect("catch_end remains in the canonical range");
    assert!(instruction.internal_subsites().is_empty());
    assert!(facts.unresolved_outcomes().iter().any(|proof| {
        matches!(
            proof,
            UnresolvedOutcomeProof::InternalSitePrerequisiteUnavailable {
                instruction,
                subsite: InstructionSubsite::CatchEndExitTuple,
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            } if *instruction == InstructionOffset::new(catch_end)
        )
    }));
}

#[test]
fn collector_safety_keeps_exception_setup_and_restore_exact() {
    let mut state = CollectorSafetyKnown::entry(0);
    set_collector_register_safe(&mut state, Register::Y(0), true);
    let restore = FrameRestore::new(1, 2).expect("larger handler frame restores");
    assert!(state.apply_frame_transfer(&FrameTransfer::Restore(restore)));
    assert_eq!(state.register_safe(Register::Y(0)), Some(false));
    assert_eq!(state.register_safe(Register::Y(1)), Some(true));

    let edge = ControlFlowEdge {
        source: InstructionOffset::new(0),
        target: Some(InstructionOffset::new(1)),
        kind: ControlFlowEdgeKind::ExceptionToHandler {
            kind: HandlerKind::Catch,
        },
        transfer: LogicalRegisterTransfer {
            term_definitions: Box::from([
                Register::X(0),
                Register::X(1),
                Register::X(2),
                Register::X(3),
            ]),
            float_definitions: Box::new([]),
            x_clobber: XRegisterClobber::From(0),
            float_clobber: FloatRegisterClobber::All,
            frame: FrameTransfer::Preserve,
        },
    };
    let CollectorSafetyState::Known(state) =
        transfer_collector_safety(&Instruction::Send, state, &edge)
    else {
        panic!("known exception transfer remains collector-safe");
    };
    assert_eq!(state.exception_marker, ExceptionMarker::Always);
    for index in 0..=3 {
        assert_eq!(state.register_safe(Register::X(index)), Some(true));
    }
    assert!(!state.all_exceptional_y_safe(2));
    assert!(bit(&state.exceptional_y_safe, 1));
}

#[test]
fn collector_safety_rejects_loader_scratch_without_guessing() {
    let edge = ControlFlowEdge {
        source: InstructionOffset::new(0),
        target: Some(InstructionOffset::new(1)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: empty_transfer(),
    };
    let result = transfer_collector_safety(
        &Instruction::Move {
            src: Operand::Register(Register::X(1023)),
            dst: Register::X(0),
        },
        CollectorSafetyKnown::entry(0),
        &edge,
    );
    assert_eq!(result, CollectorSafetyState::ProofUnavailable);
}

#[test]
fn collector_safety_accepts_y1023_and_rejects_y1024() {
    let mut state = CollectorSafetyKnown::entry(0);
    assert!(set_collector_register_safe(
        &mut state,
        Register::Y(1023),
        true
    ));
    assert_eq!(state.register_safe(Register::Y(1023)), Some(true));
    assert!(!set_collector_register_safe(
        &mut state,
        Register::Y(1024),
        true
    ));
    assert_eq!(state.register_safe(Register::Y(1024)), None);

    let edge = ControlFlowEdge {
        source: InstructionOffset::new(0),
        target: Some(InstructionOffset::new(1)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: empty_transfer(),
    };
    let CollectorSafetyState::Known(after_y1023) = transfer_collector_safety(
        &Instruction::Move {
            src: Operand::Register(Register::Y(1023)),
            dst: Register::X(0),
        },
        state,
        &edge,
    ) else {
        panic!("highest semantic Y register remains available");
    };
    assert_eq!(after_y1023.register_safe(Register::X(0)), Some(true));
    let result = transfer_collector_safety(
        &Instruction::Move {
            src: Operand::Register(Register::Y(1024)),
            dst: Register::X(0),
        },
        state,
        &edge,
    );
    assert_eq!(result, CollectorSafetyState::ProofUnavailable);
}

#[test]
fn collector_safety_entry_rejects_an_implicit_loader_scratch_argument() {
    assert!(matches!(
        collector_safety_entry_state(1023),
        CollectorSafetyState::Known(_)
    ));
    assert_eq!(
        collector_safety_entry_state(1024),
        CollectorSafetyState::ProofUnavailable
    );
}

#[test]
fn collector_safety_joins_definite_and_exceptional_facts_separately() {
    let mut safe = CollectorSafetyKnown::entry(0);
    set_collector_register_safe(&mut safe, Register::Y(0), true);
    let both_safe = safe.merge(safe);
    assert_eq!(both_safe.register_safe(Register::Y(0)), Some(true));
    let unsafe_join = CollectorSafetyKnown::entry(0);
    let merged = safe.merge(unsafe_join);
    assert_eq!(merged.register_safe(Register::Y(0)), Some(false));

    let mut exceptional = CollectorSafetyKnown::entry(0);
    set_collector_register_safe(&mut exceptional, Register::Y(0), true);
    exceptional.exception_marker = ExceptionMarker::Always;
    exceptional.exceptional_y_safe = exceptional.y_safe;
    let mixed = exceptional.merge(CollectorSafetyKnown::entry(0));
    assert_eq!(mixed.exception_marker, ExceptionMarker::Maybe);
    assert_eq!(mixed.register_safe(Register::Y(0)), Some(false));
    assert!(mixed.all_exceptional_y_safe(1));
}

#[test]
fn collector_safety_proof_unavailability_flows_through_joins() {
    let known = CollectorSafetyState::Known(CollectorSafetyKnown::entry(0));
    let unavailable = CollectorSafetyState::ProofUnavailable;
    assert_eq!(
        merge_collector_safety_state(known, unavailable),
        CollectorSafetyState::ProofUnavailable
    );
    assert_eq!(
        merge_collector_safety_state(unavailable, known),
        CollectorSafetyState::ProofUnavailable
    );
}

#[test]
fn collector_safety_models_allocation_moves_swaps_and_caller_clobbers() {
    let allocation = ControlFlowEdge {
        source: InstructionOffset::new(0),
        target: Some(InstructionOffset::new(1)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: LogicalRegisterTransfer {
            term_definitions: Box::from([Register::Y(0), Register::Y(1)]),
            float_definitions: Box::new([]),
            x_clobber: XRegisterClobber::From(0),
            float_clobber: FloatRegisterClobber::Preserve,
            frame: FrameTransfer::Open { slots: 2 },
        },
    };
    let CollectorSafetyState::Known(mut state) = transfer_collector_safety(
        &Instruction::Allocate {
            stack_need: 2,
            live: 0,
        },
        CollectorSafetyKnown::entry(2),
        &allocation,
    ) else {
        panic!("allocation stays analyzable");
    };
    assert_eq!(state.register_safe(Register::Y(0)), Some(false));
    assert_eq!(state.register_safe(Register::Y(1)), Some(false));

    let init = ControlFlowEdge {
        source: InstructionOffset::new(1),
        target: Some(InstructionOffset::new(2)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: empty_transfer(),
    };
    let CollectorSafetyState::Known(state_after_init) =
        transfer_collector_safety(&Instruction::InitYregs { regs: vec![0, 1] }, state, &init)
    else {
        panic!("initialization stays analyzable");
    };
    state = state_after_init;
    assert_eq!(state.register_safe(Register::Y(0)), Some(true));
    assert_eq!(state.register_safe(Register::Y(1)), Some(true));

    let CollectorSafetyState::Known(state_after_move) = transfer_collector_safety(
        &Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(1),
        },
        state,
        &init,
    ) else {
        panic!("move stays analyzable");
    };
    let CollectorSafetyState::Known(state_after_swap) = transfer_collector_safety(
        &Instruction::Swap {
            a: Register::X(0),
            b: Register::X(1),
        },
        state_after_move,
        &init,
    ) else {
        panic!("swap stays analyzable");
    };
    assert_eq!(state_after_swap.register_safe(Register::X(0)), Some(true));
    assert_eq!(state_after_swap.register_safe(Register::X(1)), Some(false));

    let send = ControlFlowEdge {
        source: InstructionOffset::new(2),
        target: Some(InstructionOffset::new(3)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: success_transfer(&Instruction::Send),
    };
    let CollectorSafetyState::Known(after_send) =
        transfer_collector_safety(&Instruction::Send, state_after_swap, &send)
    else {
        panic!("send result and invalidation are explicit");
    };
    assert_eq!(after_send.register_safe(Register::X(0)), Some(true));
    assert_eq!(after_send.register_safe(Register::X(1)), Some(true));
    assert_eq!(after_send.register_safe(Register::X(2)), Some(false));
}

#[test]
fn collector_safety_trims_restores_and_clears_exception_markers() {
    let mut state = CollectorSafetyKnown::entry(0);
    set_collector_register_safe(&mut state, Register::Y(0), true);
    set_collector_register_safe(&mut state, Register::Y(1), false);
    set_collector_register_safe(&mut state, Register::Y(2), true);
    assert!(state.apply_frame_transfer(&FrameTransfer::Trim {
        words: 1,
        remaining: 2,
    }));
    assert_eq!(state.register_safe(Register::Y(0)), Some(false));
    assert_eq!(state.register_safe(Register::Y(1)), Some(true));
    assert!(state.apply_frame_transfer(&FrameTransfer::Restore(
        FrameRestore::new(2, 3).expect("restore shape is ordered"),
    )));
    assert_eq!(state.register_safe(Register::Y(0)), Some(false));
    assert_eq!(state.register_safe(Register::Y(1)), Some(false));
    assert_eq!(state.register_safe(Register::Y(2)), Some(true));

    state.exception_marker = ExceptionMarker::Always;
    state.exceptional_y_safe = state.y_safe;
    state.set_x_safe(1, true);
    let edge = ControlFlowEdge {
        source: InstructionOffset::new(0),
        target: Some(InstructionOffset::new(1)),
        kind: ControlFlowEdgeKind::FallThrough,
        transfer: success_transfer(&Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        }),
    };
    let CollectorSafetyState::Known(after_overwrite) = transfer_collector_safety(
        &Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        state,
        &edge,
    ) else {
        panic!("overwrite stays analyzable");
    };
    assert_eq!(after_overwrite.exception_marker, ExceptionMarker::Never);
}

#[test]
fn collector_safety_workspace_tracks_rounding_peaks_and_limits() {
    let mut workspace = CollectorSafetyWorkspace::new(32);
    workspace
        .replace(0, 8)
        .expect("first rounded allocation fits");
    workspace
        .replace(8, 16)
        .expect("rounded replacement updates retained bytes");
    workspace
        .replace(0, 12)
        .expect("canonicalization peak includes old and new buffers");
    assert_eq!(workspace.retained, 28);
    workspace
        .replace(16, 0)
        .expect("old raw buffer is released");
    assert_eq!(workspace.retained, 12);
    assert_eq!(
        workspace.replace(0, 21),
        Err(AnalysisError::CollectorSafetyResourceLimit)
    );
    assert_eq!(
        CollectorSafetyWorkspace::new(usize::MAX).replace(1, usize::MAX),
        Err(AnalysisError::CollectorSafetyResourceLimit)
    );
}

#[test]
fn collector_safety_bounds_work_and_skips_functions_without_catch_end() {
    let mut work = 0;
    consume_collector_safety_work(&mut work, 1).expect("first edge fits the bound");
    assert_eq!(
        consume_collector_safety_work(&mut work, 1),
        Err(AnalysisError::CollectorSafetyResourceLimit)
    );

    let (mut module, catch_end) = catch_end_module(true, false);
    let structural = CompletedStructuralAnalysis {
        states: Vec::new(),
        edges_by_source: Vec::new(),
        traversal_order: (0..module.instructions.len()).collect(),
    };
    let range = 0..module.instructions.len();
    assert!(collector_safety_is_needed(&module, &range, &structural));
    module.instructions[catch_end] = Instruction::Label { n: 99 };
    assert!(!collector_safety_is_needed(&module, &range, &structural));
}

#[test]
fn internal_subsite_analysis_observes_only_a_completed_structural_cfg() {
    let module_atom = Atom::from_utf8(b"completed_cfg").unwrap();
    let function_atom = Atom::from_utf8(b"run").unwrap();
    let atom_image =
        crate::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .unwrap();
    let module_name = atom_image.locus_of(&module_atom).unwrap();
    let function_name = atom_image.locus_of(&function_atom).unwrap();
    let mut labels = crate::LabelOffsets::new();
    labels.insert(Label(1), 0);
    labels.insert(Label(2), 4);
    labels.insert(Label(3), 7);
    labels.insert(Label(4), 10);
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
            Instruction::IsInteger {
                fail: Label(2),
                src: Operand::Register(Register::X(0)),
            },
            Instruction::Jump { label: Label(3) },
            Instruction::Return,
            Instruction::Label { n: 2 },
            Instruction::Move {
                src: Operand::Register(Register::X(0)),
                dst: Register::X(0),
            },
            Instruction::Jump { label: Label(3) },
            Instruction::Label { n: 3 },
            Instruction::BsMatch {
                fail: Label(4),
                ctx: Operand::Register(Register::X(0)),
                commands: vec![BsMatchCommand::GetTail {
                    live: 1,
                    unit: 1,
                    dst: Register::X(1),
                }],
            },
            Instruction::Return,
            Instruction::Label { n: 4 },
            Instruction::Return,
        ],
        labels,
    );

    let observed_internal_site = Cell::new(0usize);
    let facts = module
        .analyze_function_with_internal_subsite_analyzer(
            &module.functions[0],
            |module, range, offset, state, function, structural, collector_safety| {
                if offset == 8 {
                    observed_internal_site.set(observed_internal_site.get() + 1);
                    assert!(matches!(
                        structural.states.get(7),
                        Some(Some(PropagatedState::Complete(_)))
                    ));
                    let site_visit = structural
                        .traversal_order
                        .iter()
                        .position(|local| *local == 8)
                        .expect("internal site was structurally visited");
                    let late_predecessor_visit = structural
                        .traversal_order
                        .iter()
                        .position(|local| *local == 6)
                        .expect("late join predecessor was structurally visited");
                    assert!(site_visit < late_predecessor_visit);
                    assert!(structural.edges_by_source[6].iter().any(|edge| {
                        edge.source == InstructionOffset::new(6)
                            && edge.target == Some(InstructionOffset::new(7))
                            && matches!(edge.kind, ControlFlowEdgeKind::Jump)
                    }));
                }
                internal_subsite_facts(
                    module,
                    range,
                    offset,
                    state,
                    function,
                    structural,
                    collector_safety,
                )
            },
        )
        .expect("compatible join reaches internal-site analysis");
    assert_eq!(observed_internal_site.get(), 1);
    assert!(facts.unresolved_outcomes().iter().any(|proof| matches!(
        proof,
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction,
            command: 0,
            ..
        } if *instruction == InstructionOffset::new(8)
    )));

    module.instructions[5] = Instruction::Allocate {
        stack_need: 1,
        live: 1,
    };
    observed_internal_site.set(0);
    let error = module
        .analyze_function_with_internal_subsite_analyzer(
            &module.functions[0],
            |module, range, offset, state, function, structural, collector_safety| {
                if offset == 8 {
                    observed_internal_site.set(observed_internal_site.get() + 1);
                }
                internal_subsite_facts(
                    module,
                    range,
                    offset,
                    state,
                    function,
                    structural,
                    collector_safety,
                )
            },
        )
        .expect_err("mutated frame join must fail structurally");
    assert!(matches!(
        error,
        AnalysisError::IncompatibleJoin { target }
            if target == InstructionOffset::new(7)
    ));
    assert_eq!(observed_internal_site.get(), 0);
}

#[test]
fn frame_restore_maps_arbitrary_valid_boundaries() {
    for restored_slots in 0..=u16::MAX {
        for source_slots in [0, restored_slots / 2, restored_slots] {
            let mapping = FrameRestore::new(source_slots, restored_slots)
                .expect("ordered frame sizes form a restore mapping");
            let trimmed_slots = restored_slots - source_slots;

            assert_eq!(mapping.source_slots(), source_slots);
            assert_eq!(mapping.restored_slots(), restored_slots);
            assert_eq!(mapping.trimmed_slots(), trimmed_slots);
            assert_eq!(
                mapping.source_y(trimmed_slots),
                (source_slots > 0).then_some(0)
            );
            assert_eq!(mapping.source_y(restored_slots), None);
            if trimmed_slots > 0 {
                assert_eq!(mapping.source_y(trimmed_slots - 1), None);
            }
            if source_slots > 0 {
                assert_eq!(mapping.source_y(restored_slots - 1), Some(source_slots - 1));
            }
        }
    }
    assert!(FrameRestore::new(1, 0).is_none());
}

#[test]
fn frame_restore_requires_matching_internal_coordinates() {
    let mapping = frame_restore(
        OpenFrame {
            slots: 2,
            removed: 13,
        },
        OpenFrame {
            slots: 5,
            removed: 10,
        },
    )
    .expect("matching nonzero frame origins map exactly");
    assert_eq!(mapping.source_slots(), 2);
    assert_eq!(mapping.restored_slots(), 5);
    assert_eq!(mapping.source_y(2), None);
    assert_eq!(mapping.source_y(3), Some(0));
    assert_eq!(mapping.source_y(4), Some(1));

    assert!(
        frame_restore(
            OpenFrame {
                slots: 3,
                removed: 13,
            },
            OpenFrame {
                slots: 5,
                removed: 10,
            },
        )
        .is_err()
    );
    assert!(
        frame_restore(
            OpenFrame {
                slots: 5,
                removed: 10,
            },
            OpenFrame {
                slots: 2,
                removed: 13,
            },
        )
        .is_err()
    );
    assert!(
        frame_restore(
            OpenFrame {
                slots: 1,
                removed: u32::MAX,
            },
            OpenFrame {
                slots: 1,
                removed: u32::MAX,
            },
        )
        .is_err()
    );
}
