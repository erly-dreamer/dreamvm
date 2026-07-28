//! Cross-scheduler old-code purge coverage.
//!
//! The holder runs on scheduler 1 while the process calling `soft_purge` or
//! `purge` runs on scheduler 0. The module is a real `.beam` fixture so the
//! frame scan exercises the same continuation-pointer identity used at run
//! time. Fixed placement keeps the request, reply, and hard-purge exit on the
//! sibling transport throughout the test.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    AtomLowerer, DreamModule, FunctionIr, Instruction, Label, LabelOffsets, Operand, Register,
    lower,
};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::{CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, OffHeapTerm, Pid as DreamPid, ReprView, Term};

const PURGER_HOME: usize = 0;
const HOLDER_HOME: usize = 1;
type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement and baseline directories only track pids owned by this VM")
}

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn lower_fixture(
    atoms: &AtomTable,
    bifs: &BifTable,
) -> (DreamModule, Arc<dreamvm_loader::ModuleRepr>) {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    let module = lower(&repr, &TableLowerer(atoms), bifs).expect("lower purge fixture");
    (module, Arc::new(repr))
}

fn version_module(atoms: &AtomTable, version: i64) -> (DreamModule, AtomIndex) {
    let module = atoms
        .intern("purge_spawn_generation")
        .expect("intern module");
    let function = atoms.intern("version").expect("intern function");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: Operand::Literal(OffHeapTerm::detach(&Term::from(version))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    (
        DreamModule::with_defaults(
            module,
            vec![FunctionIr {
                name: function.clone(),
                arity: 0,
                entry: Label(1),
            }],
            instructions,
            labels,
        ),
        function,
    )
}

struct Scenario {
    schedulers: Vec<Scheduler>,
    placement: Arc<Mutex<HashMap<LocalPidKey, usize>>>,
    module_v1: DreamModule,
    module_name: AtomIndex,
    holder: DreamPid,
    holders: Vec<DreamPid>,
}

fn stage_old_frame_on_sibling() -> Scenario {
    stage_old_frames_on_sibling("bootstrap", 1)
}

fn stage_old_frames_on_sibling(bootstrap_function: &str, expected_holders: usize) -> Scenario {
    let atoms = AtomTable::default();
    let bifs = BifTable::new();
    let (module_v1, repr_v1) = lower_fixture(&atoms, &bifs);
    let module_name = module_v1.name.clone();
    let arc_v1 = Arc::new(module_v1.clone());

    let mut primary = Scheduler::new(atoms, bifs);
    primary.register_module(Arc::clone(&arc_v1));
    primary
        .code_server()
        .load_module(Arc::clone(&arc_v1), repr_v1.loaded_info());

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of_no_steal(
        primary,
        3,
        Arc::new(move |pid| {
            *resolver_placement
                .lock()
                .expect("placement poisoned")
                .get(&local_pid_key(pid, &identity_domain))
                // BEAM-spawned children are born on the holder scheduler. The
                // harness records them explicitly as soon as their pid is known.
                .unwrap_or(&HOLDER_HOME)
        }),
    );
    let mut schedulers = set.into_schedulers();

    // Runtime helper pids predate the placement map. Record their actual homes
    // so the purge's node-wide candidate walk routes their CPC requests too.
    {
        let mut homes = placement.lock().expect("placement poisoned");
        for (home, scheduler) in schedulers.iter().enumerate() {
            for pid in scheduler.process_table().iter_pids() {
                homes.insert(local_pid_key(&pid, scheduler.vm_identity_domain()), home);
            }
        }
    }

    let identity_domain = schedulers[HOLDER_HOME].vm_identity_domain();
    let baseline: HashSet<_> = schedulers[HOLDER_HOME]
        .process_table()
        .iter_pids()
        .map(|pid| local_pid_key(&pid, identity_domain))
        .collect();
    let bootstrap_fn = schedulers[HOLDER_HOME]
        .atom_table()
        .intern(bootstrap_function)
        .expect("intern bootstrap");
    let bootstrap = schedulers[HOLDER_HOME].spawn(
        module_v1.clone(),
        EntryPoint {
            function: bootstrap_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    placement.lock().expect("placement poisoned").insert(
        local_pid_key(&bootstrap, schedulers[HOLDER_HOME].vm_identity_domain()),
        HOLDER_HOME,
    );

    let worker_name = schedulers[HOLDER_HOME]
        .atom_table()
        .intern("purge_live_frame_worker")
        .expect("intern worker name");
    let holders = (0..2_000)
        .find_map(|_| {
            let parked: Vec<_> = schedulers[HOLDER_HOME]
                .process_table()
                .iter_pids()
                .filter(|pid| {
                    !baseline.contains(&local_pid_key(
                        pid,
                        schedulers[HOLDER_HOME].vm_identity_domain(),
                    ))
                })
                .filter(|pid| {
                    schedulers[HOLDER_HOME]
                        .process_table()
                        .get(pid)
                        .is_some_and(|process| process.status == ProcessStatus::Waiting)
                })
                .collect();
            if parked.len() < expected_holders
                && let RunResult::NodeTerminated(reason) = schedulers[HOLDER_HOME].run_one()
            {
                panic!("node terminated before old-frame holder parked: {reason:?}");
            }
            (parked.len() >= expected_holders).then_some(parked)
        })
        .expect("old-frame holders did not park within 2,000 slots");
    let holder = match schedulers[HOLDER_HOME]
        .process_table()
        .whereis_name(&worker_name)
    {
        Some(RegName::Pid(pid)) => pid,
        other => panic!("registered old-frame holder missing: {other:?}"),
    };
    {
        let mut homes = placement.lock().expect("placement poisoned");
        for parked in &holders {
            homes.insert(
                local_pid_key(parked, schedulers[HOLDER_HOME].vm_identity_domain()),
                HOLDER_HOME,
            );
        }
    }
    assert!(
        holders.iter().all(|pid| schedulers[PURGER_HOME]
            .process_table()
            .live_set_handle()
            .contains(pid)),
        "the VM-wide live set must publish every sibling holder"
    );

    // Loading a distinct Arc demotes the exact generation held by the worker's
    // live frames to `old`.
    let (module_v2, repr_v2) =
        lower_fixture(schedulers[PURGER_HOME].atom_table(), &BifTable::new());
    {
        let mut code = schedulers[PURGER_HOME].code_server();
        assert_eq!(
            code.load_module(Arc::new(module_v2), repr_v2.loaded_info()),
            dreamvm_code_server::LoadResult::Upgraded
        );
        assert!(
            Arc::ptr_eq(
                code.entry(module_name.atom())
                    .expect("module entry")
                    .old
                    .as_ref()
                    .expect("old generation"),
                &arc_v1,
            ),
            "the parked holder must reference the generation demoted to old"
        );
    }

    Scenario {
        schedulers,
        placement,
        module_v1,
        module_name,
        holder,
        holders,
    }
}

fn spawn_driver(scenario: &mut Scenario, function: &str, args: Vec<Term>) -> DreamPid {
    let function = scenario.schedulers[PURGER_HOME]
        .atom_table()
        .intern(function)
        .expect("intern driver function");
    let driver = scenario.schedulers[PURGER_HOME].spawn(
        scenario.module_v1.clone(),
        EntryPoint { function, args },
        SpawnOpts::default(),
    );
    scenario
        .placement
        .lock()
        .expect("placement poisoned")
        .insert(
            local_pid_key(
                &driver,
                scenario.schedulers[PURGER_HOME].vm_identity_domain(),
            ),
            PURGER_HOME,
        );
    driver
}

fn run_driver(scenario: &mut Scenario, function: &str, args: Vec<Term>) -> Term {
    let driver = spawn_driver(scenario, function, args);

    for _ in 0..5_000 {
        match scenario.schedulers[PURGER_HOME].run_one() {
            RunResult::Exited(pid, _, value) if pid == driver => return value,
            RunResult::Exception(pid, error) if pid == driver => {
                panic!("purge driver raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
        for scheduler in scenario.schedulers.iter_mut().skip(1) {
            let _ = scheduler.run_one();
        }
    }
    panic!("purge driver did not complete within 5,000 round-robin slots");
}

fn atom_name(term: &Term) -> Option<&str> {
    match term.view() {
        ReprView::Atom(atom) => Some(atom.atom().as_str()),
        _ => None,
    }
}

#[test]
fn soft_purge_refuses_an_old_frame_owned_by_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let module = Term::atom_indexed(scenario.module_name.clone());

    let verdict = run_driver(&mut scenario, "check", vec![module]);

    assert_eq!(atom_name(&verdict), Some("false"));
    assert!(
        scenario.schedulers[PURGER_HOME]
            .code_server()
            .entry(scenario.module_name.atom())
            .expect("module entry")
            .old
            .is_some(),
        "a refused soft purge must retain the old generation"
    );
    assert!(
        scenario.schedulers[HOLDER_HOME]
            .process_table()
            .is_alive(&scenario.holder),
        "soft purge must not kill the old-code holder"
    );
}

#[test]
fn check_process_code_detects_an_old_frame_on_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let holder = Term::pid(scenario.holder.clone());
    let module = Term::atom_indexed(scenario.module_name.clone());

    let verdict = run_driver(&mut scenario, "check_cpc", vec![holder, module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    assert!(
        scenario.schedulers[HOLDER_HOME]
            .process_table()
            .is_alive(&scenario.holder),
        "check_process_code is observational and must leave its target alive"
    );
}

#[test]
fn hard_purge_follows_a_holder_that_migrated_to_another_sibling() {
    const MIGRATED_HOME: usize = 2;
    let mut scenario = stage_old_frame_on_sibling();

    scenario.schedulers[HOLDER_HOME]
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::MigrateRequest {
            pid: scenario.holder.clone(),
            requester_home: MIGRATED_HOME,
        });
    let _ = scenario.schedulers[HOLDER_HOME].run_one();
    for _ in 0..8 {
        let _ = scenario.schedulers[MIGRATED_HOME].run_one();
        if scenario.schedulers[MIGRATED_HOME]
            .process_table()
            .get(&scenario.holder)
            .is_some()
        {
            break;
        }
    }
    assert!(
        scenario.schedulers[HOLDER_HOME]
            .process_table()
            .get(&scenario.holder)
            .is_none(),
        "the old owner must release the migrated holder"
    );
    assert!(
        scenario.schedulers[MIGRATED_HOME]
            .process_table()
            .get(&scenario.holder)
            .is_some(),
        "the new owner must install the migrated holder"
    );
    assert_eq!(
        scenario.schedulers[PURGER_HOME]
            .migration_override()
            .get(&scenario.holder),
        Some(MIGRATED_HOME)
    );

    let module = Term::atom_indexed(scenario.module_name.clone());
    let verdict = run_driver(&mut scenario, "do_purge", vec![module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    assert!(
        !scenario.schedulers[MIGRATED_HOME]
            .process_table()
            .is_alive(&scenario.holder),
        "hard purge must not return before the migrated old-code holder is reaped"
    );
    assert!(
        !scenario.schedulers[PURGER_HOME]
            .process_table()
            .live_set_handle()
            .contains(&scenario.holder),
        "hard-purge completion must publish the migrated victim as dead VM-wide"
    );
}

#[test]
fn hard_purge_kills_an_old_frame_holder_on_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let module = Term::atom_indexed(scenario.module_name.clone());

    let verdict = run_driver(&mut scenario, "do_purge", vec![module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    assert!(
        scenario.schedulers[PURGER_HOME]
            .code_server()
            .entry(scenario.module_name.atom())
            .expect("module entry")
            .old
            .is_none(),
        "hard purge must remove the old generation"
    );

    assert!(
        !scenario.schedulers[HOLDER_HOME]
            .process_table()
            .is_alive(&scenario.holder),
        "hard purge must not return before the sibling-owned holder is reaped"
    );
    assert!(
        !scenario.schedulers[PURGER_HOME]
            .process_table()
            .live_set_handle()
            .contains(&scenario.holder),
        "hard-purge completion must publish the sibling victim as dead VM-wide"
    );
}

#[test]
fn hard_purge_reaps_every_victim_across_bounded_kill_batches() {
    let mut scenario = stage_old_frames_on_sibling("bootstrap_many", 12);
    let module = Term::atom_indexed(scenario.module_name.clone());
    let victims = scenario.holders.clone();
    assert_eq!(
        victims.len(),
        12,
        "fixture must cross the ten-kill batch bound"
    );

    let verdict = run_driver(&mut scenario, "do_purge", vec![module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    let live_set = scenario.schedulers[PURGER_HOME]
        .process_table()
        .live_set_handle();
    assert!(
        victims.iter().all(|pid| !live_set.contains(pid)),
        "returning hard purge must have reaped all 12 holders, including the second batch"
    );
    assert!(
        victims.iter().all(|pid| scenario.schedulers[HOLDER_HOME]
            .process_table()
            .get(pid)
            .is_none()),
        "no old-code victim may remain resident after the completion barrier"
    );
}

#[test]
fn killing_the_purger_does_not_abandon_remaining_victim_batches() {
    let mut scenario = stage_old_frames_on_sibling("bootstrap_many", 12);
    let module = Term::atom_indexed(scenario.module_name.clone());
    let victims = scenario.holders.clone();
    let driver = spawn_driver(&mut scenario, "do_purge", vec![module]);
    let live_set = scenario.schedulers[PURGER_HOME]
        .process_table()
        .live_set_handle();

    let mut injected_exit = false;
    let mut driver_returned = false;
    for _ in 0..5_000 {
        match scenario.schedulers[PURGER_HOME].run_one() {
            RunResult::Exited(pid, _, _) if pid == driver => driver_returned = true,
            RunResult::Exception(pid, _) if pid == driver => {}
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }

        if !injected_exit {
            let first_batch_outstanding = scenario.schedulers[PURGER_HOME]
                .process_table()
                .get(&driver)
                .and_then(|process| process.rare_opt())
                .and_then(|rare| rare.pending_purge_scan.as_ref())
                .and_then(|scan| scan.completion.as_ref())
                .is_some_and(|completion| {
                    completion.in_flight.len() == 10 && !completion.waiting.is_empty()
                });
            if first_batch_outstanding {
                // Model an untrappable exit aimed at the caller while its first
                // bounded batch is still live and a second batch remains unsent.
                dreamvm_code_server::kill_pids_in_old(
                    scenario.schedulers[PURGER_HOME].process_table_mut(),
                    std::slice::from_ref(&driver),
                );
                scenario.schedulers[PURGER_HOME]
                    .process_table_mut()
                    .pending_wakeups
                    .push(driver.clone());
                injected_exit = true;
            }
        }

        for scheduler in scenario.schedulers.iter_mut().skip(1) {
            let _ = scheduler.run_one();
        }

        if injected_exit
            && !live_set.contains(&driver)
            && victims.iter().all(|pid| !live_set.contains(pid))
        {
            break;
        }
    }

    assert!(
        injected_exit,
        "test must interrupt the caller while ten kills are outstanding and another batch waits"
    );
    assert!(
        !driver_returned,
        "a killed purge caller must not return to BEAM"
    );
    assert!(
        !live_set.contains(&driver),
        "the deferred caller exit must apply after purge completion"
    );
    assert!(
        victims.iter().all(|pid| !live_set.contains(pid)),
        "killing the caller must not abandon the remaining old-code victims"
    );
    assert!(
        scenario.schedulers[PURGER_HOME]
            .code_server()
            .entry(scenario.module_name.atom())
            .expect("module entry")
            .old
            .is_none(),
        "caller exit must not strand the old generation"
    );
}

/// A process born after purge candidate enumeration cannot enter the old
/// generation through DREAM's spawn-intent path. Spawn intents carry an MFA,
/// not a generation Arc; their scheduler resolves that MFA from the shared
/// module registry when the intent is drained. This is the DREAM counterpart
/// to OTP's purge-prepare rule that schedulers either call the newest instance
/// or observe a pending-purge fun marker.
#[test]
fn process_born_after_candidate_snapshot_enters_the_current_generation() {
    let atoms = AtomTable::default();
    let (old, function) = version_module(&atoms, 1);
    let (current, _) = version_module(&atoms, 2);
    let module_name = old.name.clone();

    let mut primary = Scheduler::new(atoms, BifTable::new());
    let old = Arc::new(old);
    primary.register_module(Arc::clone(&old));
    let set = SchedulerSet::build_with_home_of_no_steal(primary, 2, Arc::new(|_pid| HOLDER_HOME));
    let mut schedulers = set.into_schedulers();
    schedulers[PURGER_HOME].register_module(Arc::new(current));

    // This is the candidate-set linearization point. The child is deliberately
    // created afterward, so a purge walk over this snapshot would not scan it.
    let candidates = schedulers[PURGER_HOME]
        .process_table()
        .live_set_handle()
        .snapshot();
    let child = schedulers[HOLDER_HOME]
        .process_table_mut()
        .spawn(SpawnOpts::default());
    assert!(!candidates.contains(&child));
    assert!(
        schedulers[HOLDER_HOME]
            .process_table_mut()
            .set_spawn_intent(
                &child,
                dreamvm_process::SpawnIntent::Mfa {
                    module: module_name,
                    function,
                    args: vec![],
                },
            )
    );

    for _ in 0..8 {
        if let RunResult::Exited(pid, _, value) = schedulers[HOLDER_HOME].run_one()
            && pid == child
        {
            assert_eq!(value.as_int(), Some(2));
            return;
        }
    }
    panic!("late child did not run the current generation");
}
