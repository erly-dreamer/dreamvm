//! Graceful-shutdown liveness follows exact process publication.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::Pid as DreamPid;

fn seed_application_master(scheduler: &mut Scheduler, master: &DreamPid) {
    scheduler
        .test_seed_application_master(master.clone())
        .expect("admit application master in its VM");
}

fn drive_selected_close(scheduler: &mut Scheduler, pid: &DreamPid) {
    // Ordinary selected termination prepares its due owner-exit holder before
    // the next scheduler turn retires it. Created processes need no BEAM slot.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(1);
    while scheduler.test_contains_resident(pid) {
        assert!(
            std::time::Instant::now() < deadline,
            "selected close did not retire its resident; {}",
            scheduler.render_process_snapshot()
        );
        let _ = scheduler.run_one();
        scheduler.park_for_io_public(1);
    }
}

fn assert_shutdown_idle(scheduler: &mut Scheduler) {
    if !scheduler.graceful_shutdown_pending() {
        return;
    }
    let registry = &scheduler.arc_environment().resident_ets_registry;
    let dreamvm_ets::ResidentEtsTableLookup::Live(table) =
        registry.resolve_name(&erly_symbols::Atom::known("ac_tab"))
    else {
        panic!("shutdown remains pending without the application table");
    };
    let masters = (|| {
        let mut query = registry
            .begin_ac_tab_application_masters(&table.owner())?
            .unwrap();
        let mut found = Vec::new();
        loop {
            match query.advance()? {
                dreamvm_ets::ResidentAcTabApplicationMastersStep::Pending => {}
                dreamvm_ets::ResidentAcTabApplicationMastersStep::Master(pid) => found.push(pid),
                dreamvm_ets::ResidentAcTabApplicationMastersStep::End => {
                    return Ok::<_, dreamvm_ets::ResidentAcTabHostQueryRejection>(found);
                }
            }
        }
    })();
    panic!(
        "shutdown remains pending; application masters={masters:?}; {}",
        scheduler.render_process_snapshot()
    );
}

#[test]
fn graceful_shutdown_tracks_exact_live_set_publication() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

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
    drive_selected_close(&mut scheduler, &taskless_pid);
    assert_shutdown_idle(&mut scheduler);

    // Exercise the runnable case with a real BEAM Task rather than fabricating
    // an impossible Taskless Runnable/Exiting state.
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("node_eval_probe"))
        .expect("parse committed waiting fixture");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower waiting fixture");
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact runnable owner");
    let function = scheduler
        .atom_table()
        .intern("stuck")
        .expect("intern stuck");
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
    drive_selected_close(&mut scheduler, &runnable_pid);
    assert_shutdown_idle(&mut scheduler);

    let unpublished_pid = scheduler
        .vm_identity_domain()
        .mint_pid(4_242, 0)
        .expect("mint unpublished VM-local pid");
    assert!(!scheduler.test_contains_resident(&unpublished_pid));
    seed_application_master(&mut scheduler, &unpublished_pid);
    assert_shutdown_idle(&mut scheduler);

    let mut foreign =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let foreign_pid = foreign.test_admit_resident(SpawnOpts::default());
    assert!(
        matches!(
            scheduler.test_seed_application_master(foreign_pid),
            Err(dreamvm_term::RegionSetTermBuildRejection::PidIdentity)
        ),
        "another VM's local identity cannot enter the application table"
    );
    assert_shutdown_idle(&mut scheduler);
}
