//! Embedded shutdown command wiring and kernel-hook execution.

#![cfg(feature = "beam")]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_host_runtime::{SchedulerRuntime, ShutdownOutcome};
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets};
use dreamvm_sched::Scheduler;
use dreamvm_term::Term;

static SHUTDOWN_HOOK_RAN: AtomicBool = AtomicBool::new(false);

fn record_shutdown(_args: &[Term]) -> NativeOutcome {
    SHUTDOWN_HOOK_RAN.store(true, Ordering::Release);
    NativeOutcome::Return(Term::atom(erly_symbols::Atom::known("ok")))
}

#[test]
fn explicit_shutdown_runs_the_kernel_hook_before_joining() {
    SHUTDOWN_HOOK_RAN.store(false, Ordering::Release);

    let atoms = AtomTable::default();
    let mut bifs = BifTable::new();
    bifs.extend([(
        "embedded_shutdown_hook",
        "record",
        0,
        1,
        record_shutdown as dreamvm_error::BifFn,
    )]);
    let record_bif = bifs
        .lookup("embedded_shutdown_hook", "record", 0)
        .expect("test BIF is registered");
    let mut scheduler = Scheduler::new(atoms, bifs);

    let module_name = scheduler
        .atom_table()
        .intern("embedded_shutdown_hook")
        .expect("intern module");
    let run = scheduler.atom_table().intern("run").expect("intern run");
    let record = scheduler
        .atom_table()
        .intern("record")
        .expect("intern record");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc::new(module_name.clone(), record, 0).with_bif_ref(record_bif),
        },
        Instruction::Return,
    ];
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        module_name.clone(),
        vec![FunctionIr {
            name: run.clone(),
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        labels,
    );
    scheduler.register_module(Arc::new(module));

    scheduler.init_otp_ac_tab_ets();
    let atoms = scheduler.arc_atom_table();
    let caller = scheduler.process_table().iter_pids().next().unwrap();
    let row_key = Term::tuple3(
        Term::atom_indexed(atoms.intern("env").unwrap()),
        Term::atom_indexed(atoms.intern("kernel").unwrap()),
        Term::atom_indexed(atoms.intern("shutdown_func").unwrap()),
    );
    let value = Term::tuple2(Term::atom_indexed(module_name), Term::atom_indexed(run));
    scheduler
        .ets_registry()
        .read()
        .unwrap()
        .insert(
            &Term::atom_indexed(atoms.intern("ac_tab").unwrap()),
            &caller,
            Term::tuple2(row_key, value),
        )
        .unwrap();

    let vm = SchedulerRuntime::spawn(scheduler);
    assert_eq!(vm.shutdown(), ShutdownOutcome::Drained);
    assert!(
        SHUTDOWN_HOOK_RAN.load(Ordering::Acquire),
        "SchedulerRuntime must apply kernel shutdown hooks before joining"
    );
}
