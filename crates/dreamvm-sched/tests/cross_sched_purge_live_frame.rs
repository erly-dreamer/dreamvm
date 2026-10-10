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
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
    PortableModuleAtomImage, Register, lower,
};
use dreamvm_process::{ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{AtomIndex, Pid as DreamPid};
use erly_etf::Term;

const PURGER_HOME: usize = 0;
const HOLDER_HOME: usize = 1;
type LocalPidKey = (u32, u32);

fn local_pid_key(pid: &DreamPid, domain: &dreamvm_term::VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the placement and baseline directories only track pids owned by this VM")
}

fn reject_peer_exception(pid: &DreamPid, error: &dreamvm_interp::InterpError) -> ! {
    if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error {
        panic!(
            "fixture pid {pid:?} raised {:?}, reason {:?}, stacktrace {:?}",
            exception.class(),
            dreamvm_etf::owned_to_etf(exception.reason().clone()),
            dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
        );
    }
    panic!("fixture pid {pid:?} raised {error:?}");
}

fn selected_bifs() -> BifTable {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    bifs
}

fn activate_cpc_wrappers(scheduler: &mut Scheduler) {
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse committed CPC wrapper");
        let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower CPC wrapper with selected process providers");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate CPC wrapper");
    }
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    lower(&repr, bifs).expect("lower purge fixture")
}

fn version_module(atoms: &AtomTable, version: i64) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = "purge_spawn_generation".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "version".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let module = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let function = atoms.intern("version").expect("intern function");
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Small(version))),
            dst: Register::X(0),
        },
        Instruction::Return,
    ];
    let mut labels = LabelOffsets::new();
    labels.insert(Label(1), 0);
    (
        DreamModule::with_defaults(
            atom_image,
            module,
            vec![FunctionIr {
                name: function_locus,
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
    old_self_purger_module: Arc<ActivatedExecutionModule>,
    driver_module: Arc<ActivatedExecutionModule>,
    module_name: AtomIndex,
    holder: DreamPid,
    holders: Vec<DreamPid>,
}

fn stage_old_frame_on_sibling() -> Scenario {
    stage_old_frames_on_sibling("bootstrap", 1)
}

fn stage_old_frames_on_sibling(bootstrap_function: &str, expected_holders: usize) -> Scenario {
    let atoms = AtomTable::default();
    let bifs = selected_bifs();
    let module_v1 = lower_fixture(&bifs);
    let module_name_atom = module_v1.module_name().clone();

    let mut primary = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
    activate_cpc_wrappers(&mut primary);
    // Public registration joins this exact Arc to both CodeServer and
    // dispatch. A second direct CodeServer load would falsely demote v1
    // before the fixture publishes v2 below.
    let arc_v1 = primary
        .activate_portable_module(Arc::new(module_v1))
        .expect("activate exact v1 owner");
    let module_name = primary
        .atom_table()
        .existing(module_name_atom.as_str())
        .expect("activation interns module name");

    let placement: Arc<Mutex<HashMap<LocalPidKey, usize>>> = Arc::new(Mutex::new(HashMap::new()));
    let resolver_placement = Arc::clone(&placement);
    let identity_domain = primary.vm_identity_domain().clone();
    let set = SchedulerSet::build_with_home_of(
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
            for pid in scheduler.test_resident_pids() {
                homes.insert(local_pid_key(&pid, scheduler.vm_identity_domain()), home);
            }
        }
    }

    let baseline: HashSet<_> = schedulers
        .iter()
        .flat_map(|scheduler| {
            scheduler
                .test_resident_pids()
                .into_iter()
                .map(|pid| local_pid_key(&pid, scheduler.vm_identity_domain()))
                .collect::<Vec<_>>()
        })
        .collect();
    let bootstrap_fn = schedulers[HOLDER_HOME]
        .atom_table()
        .intern(bootstrap_function)
        .expect("intern bootstrap");
    let bootstrap = schedulers[HOLDER_HOME].spawn_activated_module(
        Arc::clone(&arc_v1),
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
            let parked: Vec<_> = schedulers
                .iter()
                .flat_map(|scheduler| {
                    scheduler
                        .test_resident_pids()
                        .into_iter()
                        .filter(|pid| {
                            !baseline.contains(&local_pid_key(pid, scheduler.vm_identity_domain()))
                                && scheduler
                                    .test_with_resident(pid, |process| {
                                        process.status == ProcessStatus::Waiting
                                    })
                                    .unwrap_or(false)
                        })
                        .collect::<Vec<_>>()
                })
                .collect();
            if parked.len() < expected_holders {
                for scheduler in &mut schedulers {
                    match scheduler.run_one() {
                        RunResult::Exception(pid, error) => reject_peer_exception(&pid, &error),
                        RunResult::Exited(pid, reason, _)
                            if !matches!(reason, SchedulerExitReason::Normal) =>
                        {
                            panic!("bootstrap peer {pid:?} exited {reason:?}")
                        }
                        RunResult::NodeTerminated(reason) => {
                            panic!("node terminated before old-frame holder parked: {reason:?}")
                        }
                        _ => {}
                    }
                }
            }
            (parked.len() >= expected_holders).then_some(parked)
        })
        .expect("old-frame holders did not park within 2,000 slots");
    let holder = match schedulers[HOLDER_HOME]
        .test_with_resident_ops(|residents| residents.whereis_name(&worker_name))
    {
        Some(RegName::Pid(pid)) => pid,
        other => panic!("registered old-frame holder missing: {other:?}"),
    };
    {
        let mut homes = placement.lock().expect("placement poisoned");
        for (home, scheduler) in schedulers.iter().enumerate() {
            for parked in &holders {
                if scheduler.test_contains_resident(parked) {
                    homes.insert(local_pid_key(parked, scheduler.vm_identity_domain()), home);
                }
            }
        }
    }
    let vm_live =
        schedulers[PURGER_HOME].test_with_resident_ops(|residents| residents.vm_live_pids());
    assert!(
        holders.iter().all(|pid| vm_live.contains(pid)),
        "the VM-wide live set must publish every sibling holder"
    );

    eprintln!(
        "old-frame holder before v2: {}",
        schedulers[HOLDER_HOME].render_process_snapshot()
    );

    // Loading a distinct Arc demotes the exact generation held by the worker's
    // live frames to `old`.
    let module_v2 = lower_fixture(&selected_bifs());
    let arc_v2 = schedulers[PURGER_HOME]
        .activate_portable_module(Arc::new(module_v2))
        .expect("joined v2 registration must demote v1");
    {
        let code = schedulers[PURGER_HOME].code_server();
        let entry = code.entry(module_name.atom()).expect("module entry");
        assert!(
            std::ptr::eq(
                entry.current_module().expect("current generation"),
                arc_v2.as_ref()
            ),
            "joined dispatch and CodeServer current must retain the exact v2 Arc"
        );
        assert!(
            std::ptr::eq(entry.old_module().expect("old generation"), arc_v1.as_ref()),
            "the parked holder must reference the generation demoted to old"
        );
    }

    Scenario {
        schedulers,
        placement,
        old_self_purger_module: arc_v1,
        driver_module: arc_v2,
        module_name,
        holder,
        holders,
    }
}

fn spawn_driver_from(
    scenario: &mut Scenario,
    module: Arc<ActivatedExecutionModule>,
    function: &str,
    args: Vec<Term>,
) -> DreamPid {
    let function = scenario.schedulers[PURGER_HOME]
        .atom_table()
        .intern(function)
        .expect("intern driver function");
    let entry = scenario.schedulers[PURGER_HOME]
        .prepare_selected_direct_entry(function, &args)
        .expect("prepare purge driver arguments");
    let driver = scenario.schedulers[PURGER_HOME].spawn_activated_module(
        module,
        entry,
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

fn spawn_driver(scenario: &mut Scenario, function: &str, args: Vec<Term>) -> DreamPid {
    let current = scenario.schedulers[PURGER_HOME]
        .acquire_current_dispatch_module(&scenario.module_name)
        .expect("purge fixture retains its current generation");
    assert!(
        Arc::ptr_eq(&current, &scenario.driver_module),
        "a purge observer must execute current code rather than join the old-code victims"
    );
    let driver_module = Arc::clone(&scenario.driver_module);
    spawn_driver_from(scenario, driver_module, function, args)
}

fn run_driver(scenario: &mut Scenario, function: &str, args: Vec<Term>) -> Term {
    let driver = spawn_driver(scenario, function, args);

    for _ in 0..5_000 {
        match scenario.schedulers[PURGER_HOME].run_one() {
            RunResult::Exited(pid, _, value) if pid == driver => {
                return dreamvm_etf::owned_to_etf(value).expect("project purge result");
            }
            RunResult::Exception(pid, error) => reject_peer_exception(&pid, &error),
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
        for scheduler in scenario.schedulers.iter_mut().skip(1) {
            if let RunResult::Exception(pid, error) = scheduler.run_one() {
                reject_peer_exception(&pid, &error);
            }
        }
    }
    panic!("purge driver did not complete within 5,000 round-robin slots");
}

fn atom_name(term: &Term) -> Option<&str> {
    match term {
        Term::Atom(atom) => Some(atom.as_str()),
        _ => None,
    }
}

#[test]
fn soft_purge_refuses_an_old_frame_owned_by_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let module = Term::Atom(scenario.module_name.atom().clone());

    let verdict = run_driver(&mut scenario, "check", vec![module]);

    assert_eq!(atom_name(&verdict), Some("false"));
    assert!(
        scenario.schedulers[PURGER_HOME]
            .code_server()
            .has_old_code(scenario.module_name.atom()),
        "a refused soft purge must retain the old generation"
    );
    assert!(
        scenario.schedulers[HOLDER_HOME]
            .test_with_resident_ops(|residents| residents.is_alive(&scenario.holder)),
        "soft purge must not kill the old-code holder"
    );
}

#[test]
fn check_process_code_detects_an_old_frame_on_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let holder = Term::Pid(scenario.holder.to_erly());
    let module = Term::Atom(scenario.module_name.atom().clone());

    let verdict = run_driver(&mut scenario, "check_cpc", vec![holder, module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    assert!(
        scenario.schedulers[HOLDER_HOME]
            .test_with_resident_ops(|residents| residents.is_alive(&scenario.holder)),
        "check_process_code is observational and must leave its target alive"
    );
}

#[test]
fn hard_purge_kills_an_old_frame_holder_on_a_sibling_scheduler() {
    let mut scenario = stage_old_frame_on_sibling();
    let module = Term::Atom(scenario.module_name.atom().clone());

    let verdict = run_driver(&mut scenario, "do_purge", vec![module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    assert!(
        !scenario.schedulers[PURGER_HOME]
            .code_server()
            .has_old_code(scenario.module_name.atom()),
        "hard purge must remove the old generation"
    );

    assert!(
        !scenario.schedulers[HOLDER_HOME]
            .test_with_resident_ops(|residents| residents.is_alive(&scenario.holder)),
        "hard purge must not return before the sibling-owned holder is reaped"
    );
    let vm_live = scenario.schedulers[PURGER_HOME]
        .test_with_resident_ops(|residents| residents.vm_live_pids());
    assert!(
        !vm_live.contains(&scenario.holder),
        "hard-purge completion must publish the sibling victim as dead VM-wide"
    );
}

#[test]
fn hard_purge_reaps_every_victim_across_bounded_kill_batches() {
    let mut scenario = stage_old_frames_on_sibling("bootstrap_many", 12);
    let module = Term::Atom(scenario.module_name.atom().clone());
    let victims = scenario.holders.clone();
    assert_eq!(
        victims.len(),
        12,
        "fixture must cross the ten-kill batch bound"
    );

    let verdict = run_driver(&mut scenario, "do_purge", vec![module]);

    assert_eq!(atom_name(&verdict), Some("true"));
    let vm_live = scenario.schedulers[PURGER_HOME]
        .test_with_resident_ops(|residents| residents.vm_live_pids());
    assert!(
        victims.iter().all(|pid| !vm_live.contains(pid)),
        "returning hard purge must have reaped all 12 holders, including the second batch"
    );
    assert!(
        victims.iter().all(|pid| scenario
            .schedulers
            .iter()
            .all(|scheduler| !scheduler.test_contains_resident(pid))),
        "no old-code victim may remain resident after the completion barrier"
    );
}

#[test]
fn killing_the_purger_does_not_abandon_remaining_victim_batches() {
    let mut scenario = stage_old_frames_on_sibling("bootstrap_many", 12);
    let module = Term::Atom(scenario.module_name.atom().clone());
    let victims = scenario.holders.clone();
    let old_self_purger = Arc::clone(&scenario.old_self_purger_module);
    let driver = spawn_driver_from(&mut scenario, old_self_purger, "do_purge", vec![module]);
    let mut saw_bounded_batch = false;
    let mut driver_returned_normally = false;
    for _ in 0..5_000 {
        match scenario.schedulers[PURGER_HOME].run_one() {
            RunResult::Exited(pid, reason, _) if pid == driver => {
                driver_returned_normally = matches!(reason, SchedulerExitReason::Normal);
            }
            RunResult::Exception(pid, _) if pid == driver => {}
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }

        saw_bounded_batch |= scenario.schedulers[PURGER_HOME]
            .test_with_resident(&driver, |process| {
                process
                    .rare_opt()
                    .and_then(|rare| rare.pending_purge_scan.as_ref())
                    .and_then(|scan| scan.completion.as_ref())
                    .is_some_and(|completion| {
                        completion.in_flight.len() == 10 && !completion.waiting.is_empty()
                    })
            })
            .unwrap_or(false);

        for scheduler in scenario.schedulers.iter_mut().skip(1) {
            let _ = scheduler.run_one();
        }

        let driver_dead = scenario.schedulers[PURGER_HOME]
            .test_with_resident_ops(|residents| !residents.is_alive(&driver));
        let vm_live = scenario.schedulers[PURGER_HOME]
            .test_with_resident_ops(|residents| residents.vm_live_pids());
        if saw_bounded_batch && driver_dead && victims.iter().all(|pid| !vm_live.contains(pid)) {
            break;
        }
    }

    assert!(
        saw_bounded_batch,
        "the old-code purger must retain itself while ten kills are outstanding and another batch waits"
    );
    assert!(
        !driver_returned_normally,
        "the old-code purger must be killed after its sibling victim batches rather than return normally"
    );
    assert!(
        scenario.schedulers[PURGER_HOME]
            .test_with_resident_ops(|residents| !residents.is_alive(&driver)),
        "the deferred caller exit must apply after purge completion"
    );
    let vm_live = scenario.schedulers[PURGER_HOME]
        .test_with_resident_ops(|residents| residents.vm_live_pids());
    assert!(
        victims.iter().all(|pid| !vm_live.contains(pid)),
        "killing the caller must not abandon the remaining old-code victims"
    );
    assert!(
        !scenario.schedulers[PURGER_HOME]
            .code_server()
            .has_old_code(scenario.module_name.atom()),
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
    let module_name_atom = old.module_name().clone();

    let mut primary = Scheduler::new(atoms, BifTable::new()).expect("qualified test VM clock");
    primary
        .activate_portable_module(Arc::new(old))
        .expect("activate exact old owner");
    let module_name = primary
        .atom_table()
        .existing(module_name_atom.as_str())
        .expect("activation interns module name");
    let set = SchedulerSet::build_with_home_of(primary, 2, Arc::new(|_pid| HOLDER_HOME));
    let mut schedulers = set.into_schedulers();
    schedulers[PURGER_HOME]
        .activate_portable_module(Arc::new(current))
        .expect("activate exact current owner");

    // This is the candidate-set linearization point. The child is deliberately
    // created afterward, so a purge walk over this snapshot would not scan it.
    let candidates =
        schedulers[PURGER_HOME].test_with_resident_ops(|residents| residents.vm_live_pids());
    let child = schedulers[HOLDER_HOME]
        .test_admit_pending_beam(
            SpawnOpts::default(),
            dreamvm_process::SpawnIntent::Mfa {
                module: module_name,
                function,
                args: vec![],
            },
        )
        .expect("pending BEAM child admission");
    assert!(!candidates.contains(&child));

    for _ in 0..8 {
        if let RunResult::Exited(pid, _, value) = schedulers[HOLDER_HOME].run_one()
            && pid == child
        {
            assert_eq!(
                dreamvm_etf::owned_to_etf(value).expect("project version"),
                Term::SmallInteger(2)
            );
            return;
        }
    }
    panic!("late child did not run the current generation");
}
