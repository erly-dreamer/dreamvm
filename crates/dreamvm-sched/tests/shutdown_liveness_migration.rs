//! Graceful shutdown of a migrated fallback application master.
//!
//! OTP's application table is node-wide, while each DREAM scheduler owns only
//! its resident process records. The embedded runtime drives shutdown from the
//! primary scheduler. This test uses committed BEAM bytecode for a trapping,
//! parked application master, drives the real migration handoff, and verifies
//! that the primary's controller-free fallback routes `shutdown` to its sibling.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{Pid as DreamPid, Term};
use erly_symbols::Pid as ErlPid;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn load_fallback_master(scheduler: &mut Scheduler) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes("node_eval_probe");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse committed node_eval_probe.beam");
    let module = lower(
        &repr,
        &TableLowerer(scheduler.atom_table()),
        &BifTable::new(),
    )
    .expect("lower node_eval_probe");
    scheduler.register_module(Arc::new(module.clone()));
    module
}

fn seed_application_master(scheduler: &mut Scheduler, master: &ErlPid) {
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
            Term::tuple2(row_key, Term::pid(DreamPid::new(master.clone()))),
        )
        .expect("insert application master row");
}

#[test]
fn migrated_fallback_master_receives_shutdown_and_finishes_bounded_drain() {
    const PRIMARY: usize = 0;
    const SIBLING: usize = 1;

    let mut primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let module = load_fallback_master(&mut primary);
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_| PRIMARY));
    let mut schedulers = set.into_schedulers();
    for scheduler in &mut schedulers {
        scheduler.set_steal_enabled(false);
    }

    let shutdown_master = schedulers[PRIMARY]
        .atom_table()
        .intern("shutdown_master")
        .expect("intern shutdown_master/0");
    let master = schedulers[PRIMARY].spawn(
        module,
        EntryPoint {
            function: shutdown_master,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    assert!(matches!(
        schedulers[PRIMARY].run_one(),
        RunResult::Waiting(ref pid) if pid == &master
    ));
    assert_eq!(
        schedulers[PRIMARY]
            .process_table()
            .get(&master)
            .expect("master is resident")
            .status,
        ProcessStatus::Waiting
    );

    seed_application_master(&mut schedulers[PRIMARY], &master);
    assert!(schedulers[PRIMARY].graceful_shutdown_pending());

    schedulers[PRIMARY]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: DreamPid::new(master.clone()),
            requester_home: SIBLING,
        });
    let _ = schedulers[PRIMARY].run_one();
    assert!(
        !schedulers[PRIMARY].process_table().contains(&master),
        "the application master left the primary table"
    );

    let _ = schedulers[SIBLING].run_one();
    assert!(
        schedulers[SIBLING].process_table().contains(&master),
        "the sibling installed the migrated application master"
    );
    assert!(
        schedulers[PRIMARY].graceful_shutdown_pending(),
        "the primary drain must remain open for the sibling-owned master"
    );
    schedulers[PRIMARY].begin_shutdown_drain();

    let shutdown_received = schedulers[PRIMARY]
        .atom_table()
        .intern("shutdown_received")
        .expect("intern shutdown_received");
    let mut master_exit = None;
    for _ in 0..64 {
        let _ = schedulers[PRIMARY].run_one();
        if let RunResult::Exited(pid, reason, value) = schedulers[SIBLING].run_one()
            && pid == master
        {
            master_exit = Some((reason, value));
            break;
        }
    }

    let (reason, value) = master_exit.expect("bounded drain must reap the migrated master");
    assert_eq!(reason, ExitReason::Normal);
    assert_eq!(value.as_atom(), Some(&shutdown_received));
    assert!(
        !schedulers[PRIMARY].graceful_shutdown_pending(),
        "the shared liveness view must clear after the owning scheduler reaps the master"
    );
}
