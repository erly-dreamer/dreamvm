//! Graceful-shutdown liveness follows exact process publication.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{ExitStatusReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::Scheduler;
use dreamvm_term::{Pid as DreamPid, Term};

fn seed_application_master(scheduler: &mut Scheduler, master: &DreamPid) {
    scheduler.init_otp_ac_tab_ets();
    let atoms = scheduler.arc_atom_table();
    let caller = scheduler
        .process_table()
        .iter_pids()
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

    let pending = scheduler
        .process_table_mut()
        .reserve_child_process(SpawnOpts::default())
        .expect("reserve pending application master");
    let pending_pid = pending.pid().clone();
    let pending_generation = pending.directory_generation();
    pending.publish(scheduler.process_table_mut());
    seed_application_master(&mut scheduler, &pending_pid);
    assert!(scheduler.graceful_shutdown_pending());

    scheduler
        .process_table_mut()
        .activate_child_process(&pending_pid, pending_generation, ProcessStatus::Runnable)
        .expect("activate application master");
    assert!(scheduler.graceful_shutdown_pending());

    scheduler
        .process_table_mut()
        .get_mut(&pending_pid)
        .expect("application master remains resident")
        .transition_to_exiting(ExitStatusReason { is_normal: true });
    assert!(scheduler.graceful_shutdown_pending());

    scheduler
        .process_table_mut()
        .remove_process_halted(&pending_pid);
    assert!(!scheduler.graceful_shutdown_pending());

    let unpublished = scheduler
        .process_table_mut()
        .reserve_direct_process(SpawnOpts::default())
        .expect("reserve unpublished process");
    let unpublished_pid = unpublished.pid().clone();
    seed_application_master(&mut scheduler, &unpublished_pid);
    assert!(!scheduler.graceful_shutdown_pending());
    drop(unpublished);

    let mut foreign = Scheduler::new(AtomTable::default(), BifTable::new());
    let foreign_pid = foreign.process_table_mut().spawn(SpawnOpts::default());
    seed_application_master(&mut scheduler, &foreign_pid);
    assert!(!scheduler.graceful_shutdown_pending());
}
