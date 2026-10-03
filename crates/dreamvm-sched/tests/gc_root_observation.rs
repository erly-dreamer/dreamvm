//! Exact ordinary running-process GC root-composition observation.

#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::PreparedTermBuildPlan;

/// Build a process with a one-slot X live hint, one heap-bearing value beyond
/// that hint, and two heap-bearing Y slots at an explicit ordinary
/// slot-boundary collection. The arena collector examines the whole allocated
/// X bank and must retain X1, while the snapshot collector uses the hint. The
/// only other root is the always-present caught-stacktrace slot.
fn observed_gc_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let atoms = ["observed_gc", "run", "erlang", "garbage_collect"].map(erly_symbols::Atom::known);
    let image = dreamvm_ir::PortableModuleAtomImage::new(atoms.to_vec()).expect("portable atoms");
    let mod_name = image.locus_of(&atoms[0]).expect("module locus");
    let func_locus = image.locus_of(&atoms[1]).expect("function locus");
    let func_name = atom_table.intern("run").expect("entry atom");
    let erlang = image.locus_of(&atoms[2]).expect("erlang locus");
    let garbage_collect = image.locus_of(&atoms[3]).expect("GC locus");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 2,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(1),
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::X(1),
        },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: erlang,
                function: garbage_collect,
                arity: 0,
                bif_slot: None,
            },
        },
        Instruction::Move {
            src: Operand::Register(Register::X(1)),
            dst: Register::X(0),
        },
        Instruction::Deallocate { n: 2 },
        Instruction::Return,
    ];

    let mut label_offsets = LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    (
        DreamModule::with_defaults(
            image,
            mod_name,
            vec![FunctionIr {
                name: func_locus,
                arity: 1,
                entry: Label(1),
            }],
            instructions,
            label_offsets,
        ),
        func_name,
    )
}

#[test]
fn explicit_running_process_gc_records_exact_x_y_and_other_slots() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual GC wrapper");
        let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual GC wrapper");
        scheduler
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate exact GC wrapper");
    }
    let (module, function) = observed_gc_module(scheduler.atom_table());
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate GC observation module");
    let plan = PreparedTermBuildPlan::build(0, |builder, _| {
        let head = builder.small(42)?;
        let tail = builder.nil()?;
        let list = builder.cons(head, tail)?;
        builder.select_result(list)
    })
    .expect("prepare list argument");
    let (argument, incident) = scheduler
        .test_with_resident_ops(|residents| {
            residents.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(
                    lease,
                    plan,
                    |_| -> Result<dreamvm_term::AtomIndex, core::convert::Infallible> {
                        unreachable!("integer list has no atoms")
                    },
                )
            })
        })
        .expect("build exact VM list argument");
    assert!(!incident);
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![argument],
        },
        SpawnOpts::default(),
    );

    for _ in 0..20 {
        if let RunResult::Exited(exited, _, value) = scheduler.run_one()
            && exited == pid
        {
            assert!(
                matches!(&dreamvm_etf::owned_to_etf(value).expect("project returned list"),
                erly_etf::Term::List { elements, tail } if elements == &vec![erly_etf::Term::SmallInteger(42)] && matches!(tail.as_ref(), erly_etf::Term::Nil))
            );
            break;
        }
    }
    assert!(
        !scheduler.test_contains_resident(&pid),
        "observed process must run to completion"
    );

    let roots = scheduler.take_running_process_gc_root_observation();
    assert_eq!(roots.running_process_collections(), 1);
    let expected_x_slots = 1;
    assert_eq!(roots.x_register_root_slots(), expected_x_slots);
    assert_eq!(roots.y_stack_root_slots(), 2);
    assert_eq!(roots.other_root_slots(), 1);
    assert_eq!(roots.running_process_root_slots(), expected_x_slots + 2 + 1);

    let expected_x_extent = 1;
    assert_eq!(roots.max_x_register_extent(), expected_x_extent);
    assert_eq!(roots.max_y_stack_extent(), 2);
    assert_eq!(roots.category_seal_enumerations(), 1);
    assert_eq!(roots.category_seal_slots(), expected_x_slots + 2 + 1);
    assert_eq!(roots.retained_zero_categories(), 11);
    assert_eq!(roots.inbox_front_slots(), 0);
    assert_eq!(roots.inbox_back_slots(), 0);
    assert_eq!(
        scheduler.running_process_gc_root_observation(),
        Default::default(),
        "take must reset this stopped scheduler's counters"
    );
}
