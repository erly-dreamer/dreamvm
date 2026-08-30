//! Graceful-shutdown liveness follows exact process publication.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, PortableModuleAtomImage,
};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{Pid as DreamPid, Term};

fn seed_application_master(scheduler: &mut Scheduler, master: &DreamPid) {
    scheduler.init_otp_ac_tab_ets();
    let atoms = scheduler.arc_atom_table();
    let caller = scheduler
        .test_resident_pids()
        .into_iter()
        .next()
        .expect("runtime helper pid");
    let table = Term::atom_indexed(atoms.intern("ac_tab").expect("intern ac_tab"));
    let row_key = Term::tuple2(
        Term::atom_indexed(
            atoms
                .intern("application_master")
                .expect("intern application_master"),
        ),
        Term::atom_indexed(
            atoms
                .intern("shutdown_liveness_test")
                .expect("intern application name"),
        ),
    );
    scheduler
        .ets_registry()
        .read()
        .expect("ETS registry lock")
        .insert(
            &table,
            &caller,
            Term::tuple2(row_key, Term::pid(master.clone())),
        )
        .expect("insert application master row");
}

#[test]
fn graceful_shutdown_tracks_exact_live_set_publication() {
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());

    let taskless_pid = scheduler.test_admit_resident(SpawnOpts::default());
    scheduler
        .test_with_resident_mut_rescheduled(&taskless_pid, |process| {
            process.status = ProcessStatus::Created;
        })
        .expect("park lifecycle-only resident before publication check");
    seed_application_master(&mut scheduler, &taskless_pid);
    assert!(scheduler.graceful_shutdown_pending());

    // A lifecycle-only resident never enters a BEAM run lane. It remains live
    // while Created and closes directly through the owner's terminal path.
    assert_eq!(
        scheduler.test_with_resident(&taskless_pid, |process| process.status.clone()),
        Some(ProcessStatus::Created)
    );
    scheduler.terminate_process(&taskless_pid, ExitReason::Normal);
    assert!(!scheduler.graceful_shutdown_pending());

    // Exercise the runnable case with a real BEAM Task rather than fabricating
    // an impossible Taskless Runnable/Exiting state.
    let module_atom: erly_symbols::Atom =
        "shutdown_live_set_runnable".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let module_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let module = DreamModule::with_defaults(
        atom_image,
        module_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        vec![Instruction::Label { n: 1 }, Instruction::Return],
        LabelOffsets::from_iter([(Label(1), 0)]),
    );
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact runnable owner");
    let function = scheduler.atom_table().intern("run").expect("intern run");
    let runnable_pid = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: Vec::new(),
        },
        SpawnOpts::default(),
    );
    seed_application_master(&mut scheduler, &runnable_pid);
    assert_eq!(
        scheduler.test_with_resident(&runnable_pid, |process| process.status.clone()),
        Some(ProcessStatus::Runnable)
    );
    assert!(scheduler.graceful_shutdown_pending());
    scheduler.terminate_process(&runnable_pid, ExitReason::Normal);
    assert!(!scheduler.graceful_shutdown_pending());

    let unpublished_pid = scheduler
        .vm_identity_domain()
        .mint_pid(4_242, 0)
        .expect("mint unpublished VM-local pid");
    assert!(!scheduler.test_contains_resident(&unpublished_pid));
    seed_application_master(&mut scheduler, &unpublished_pid);
    assert!(!scheduler.graceful_shutdown_pending());

    let mut foreign = Scheduler::new(AtomTable::default(), BifTable::new());
    let foreign_pid = foreign.test_admit_resident(SpawnOpts::default());
    seed_application_master(&mut scheduler, &foreign_pid);
    assert!(!scheduler.graceful_shutdown_pending());
}
