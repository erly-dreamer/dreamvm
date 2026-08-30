//! Exact ordinary running-process GC root-composition observation.

#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::Term;

/// Build a process with a one-slot X live hint, one heap-bearing value beyond
/// that hint, and two heap-bearing Y slots at an explicit ordinary
/// slot-boundary collection. The arena collector examines the whole allocated
/// X bank and must retain X1, while the snapshot collector uses the hint. The
/// only other root is the always-present caught-stacktrace slot.
fn observed_gc_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let mod_name = atom_table.intern("observed_gc").expect("intern module");
    let func_name = atom_table.intern("run").expect("intern function");
    let erlang = atom_table.intern("erlang").expect("intern erlang");
    let garbage_collect = atom_table
        .intern("garbage_collect")
        .expect("intern garbage_collect");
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
            mod_name,
            vec![FunctionIr {
                name: func_name.clone(),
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
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let (module, function) = observed_gc_module(scheduler.atom_table());
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate GC observation module");
    let pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![Term::cons(Term::int(42), Term::nil())],
        },
        SpawnOpts::default(),
    );

    for _ in 0..20 {
        if let RunResult::Exited(exited, _, value) = scheduler.run_one()
            && exited == pid
        {
            assert!(matches!(value.view(), dreamvm_term::ReprView::Cons(_, _)));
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
    #[cfg(feature = "unsafe-arena")]
    let expected_x_extent = 16;
    #[cfg(not(feature = "unsafe-arena"))]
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
