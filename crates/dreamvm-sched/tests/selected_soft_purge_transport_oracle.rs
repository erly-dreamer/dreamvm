#![cfg(feature = "beam")]

//! Selected two-scheduler soft-purge transport and lifecycle oracle.
//!
//! This test runs the real `purge_live_frame.beam` fixture with the caller and
//! old-code holder pinned to different scheduler homes. It protects the
//! selected authority in which `code:soft_purge/1` parks behind rootless
//! current-process-code requests, receives the sibling result exactly once,
//! and retains or removes the old module generation according to the
//! `mise.toml`-pinned OTP contract.
//!
//! The first scenario pins the refused-then-successful verdict sequence, the
//! current-PC reduction charge, and the absence of legacy introspection roots.
//! The second routes a real cross-scheduler exit to a `trap_exit` caller while
//! its purge scan is parked. The original trap and scan retain their reply
//! barrier while the trapped EXIT converts before the caller resumes. Neither
//! the purge body nor the sibling scan may replay. These checks make the
//! fixture a differential
//! guard for selected transport, accounting, and trap lifecycle rather than a
//! scheduler-local mock of the purge answer.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ProcessExecutionRootKind, ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::{
    CrossSchedSignal, EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet,
};
use dreamvm_term::{AtomIndex, OwnedTerm, Pid as DreamPid, VmIdentityDomain};

use erly_etf::Term;

const CALLER_HOME: usize = 0;
const HOLDER_HOME: usize = 1;
const DRIVE_BUDGET: usize = 5_000;

type LocalPidKey = (u32, u32);
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the purge placement table contains only local pids")
}

fn selected_bifs() -> BifTable {
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    bifs
}

fn activate_cpc_wrappers(scheduler: &mut Scheduler) {
    {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
            .expect("parse pinned CPC wrapper");
        let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
            .expect("lower CPC wrapper");
        scheduler
            .activate_portable_module(Arc::new(module))
            .expect("activate CPC wrapper");
    }
}

fn lower_fixture(bifs: &BifTable) -> DreamModule {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    lower(&repr, bifs).expect("lower purge live-frame fixture")
}

struct Scenario {
    schedulers: Vec<Scheduler>,
    placement: Placement,
    module_v2: Arc<ActivatedExecutionModule>,
    module_name: AtomIndex,
    holder: DreamPid,
}

impl Scenario {
    fn new() -> Self {
        let atoms = AtomTable::default();
        let bifs = selected_bifs();
        let module_v1 = lower_fixture(&bifs);
        let module_name_atom = module_v1.module_name().clone();
        let mut primary = Scheduler::new(atoms, bifs).expect("qualified test VM clock");
        activate_cpc_wrappers(&mut primary);
        let arc_v1 = primary
            .activate_portable_module(Arc::new(module_v1))
            .expect("publish fixture v1 through joined activation");

        let module_name = primary
            .atom_table()
            .intern(module_name_atom.as_str())
            .expect("intern module");

        let placement: Placement = Arc::new(Mutex::new(HashMap::new()));
        let resolver_placement = Arc::clone(&placement);
        let identity_domain = primary.vm_identity_domain().clone();
        let set = SchedulerSet::build_with_home_of(
            primary,
            2,
            Arc::new(move |pid| {
                *resolver_placement
                    .lock()
                    .expect("placement table poisoned")
                    .get(&local_pid_key(pid, &identity_domain))
                    .unwrap_or(&HOLDER_HOME)
            }),
        );
        let mut schedulers = set.into_schedulers();

        {
            let mut homes = placement.lock().expect("placement table poisoned");
            for (home, scheduler) in schedulers.iter().enumerate() {
                for pid in scheduler.test_resident_pids() {
                    homes.insert(local_pid_key(&pid, scheduler.vm_identity_domain()), home);
                }
            }
        }

        let bootstrap_function = schedulers[HOLDER_HOME]
            .atom_table()
            .intern("bootstrap")
            .expect("intern bootstrap");
        let bootstrap = schedulers[HOLDER_HOME].spawn_activated_module(
            Arc::clone(&arc_v1),
            EntryPoint {
                function: bootstrap_function,
                args: vec![],
            },
            SpawnOpts::default(),
        );
        placement.lock().expect("placement table poisoned").insert(
            local_pid_key(&bootstrap, schedulers[HOLDER_HOME].vm_identity_domain()),
            HOLDER_HOME,
        );

        let worker_name = schedulers[HOLDER_HOME]
            .atom_table()
            .intern("purge_live_frame_worker")
            .expect("intern worker name");
        let holder = (0..DRIVE_BUDGET)
            .find_map(|_| {
                let found = match schedulers[HOLDER_HOME]
                    .test_with_resident_ops(|residents| residents.whereis_name(&worker_name))
                {
                    Some(RegName::Pid(pid)) => schedulers[HOLDER_HOME]
                        .test_with_resident(&pid, |process| process.status.clone())
                        .filter(|status| status == &ProcessStatus::Waiting)
                        .map(|_| pid),
                    _ => None,
                };
                if found.is_none() {
                    match schedulers[HOLDER_HOME].run_one() {
                        RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                            panic!("node terminated before old-frame holder parked")
                        }
                        _ => {}
                    }
                }
                found
            })
            .expect("old-frame holder did not park");
        placement.lock().expect("placement table poisoned").insert(
            local_pid_key(&holder, schedulers[HOLDER_HOME].vm_identity_domain()),
            HOLDER_HOME,
        );

        let module_v2 = lower_fixture(&selected_bifs());
        let arc_v2 = schedulers[CALLER_HOME]
            .activate_portable_module(Arc::new(module_v2))
            .expect("publish fixture v2 and demote v1");
        let code_server = schedulers[CALLER_HOME].code_server();
        let code_entry = code_server
            .entry(module_name.atom())
            .expect("fixture code entry");
        assert!(std::ptr::eq(
            code_entry.current_module().expect("current generation"),
            arc_v2.as_ref()
        ));
        assert!(std::ptr::eq(
            code_entry.old_module().expect("old generation"),
            arc_v1.as_ref()
        ));

        drop(code_server);

        Self {
            schedulers,
            placement,
            module_v2: arc_v2,
            module_name,
            holder,
        }
    }

    fn start_driver(&mut self, function: &str, args: Vec<Term>) -> DreamPid {
        let function = self.schedulers[CALLER_HOME]
            .atom_table()
            .intern(function)
            .expect("intern fixture driver");
        let entry = self.schedulers[CALLER_HOME]
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare purge arguments");
        let driver = self.schedulers[CALLER_HOME].spawn_activated_module(
            Arc::clone(&self.module_v2),
            entry,
            SpawnOpts::default(),
        );
        self.placement
            .lock()
            .expect("placement table poisoned")
            .insert(
                local_pid_key(&driver, self.schedulers[CALLER_HOME].vm_identity_domain()),
                CALLER_HOME,
            );
        driver
    }

    fn drive_until_terminal(&mut self, driver: &DreamPid) -> (SchedulerExitReason, OwnedTerm) {
        for _ in 0..DRIVE_BUDGET {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::Exited(pid, reason, value) if &pid == driver => {
                        return (reason, value);
                    }
                    RunResult::Exception(pid, error) if &pid == driver => {
                        panic!("soft-purge fixture driver raised: {error:?}")
                    }
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving soft purge")
                    }
                    _ => {}
                }
            }
        }
        let state = self.schedulers[CALLER_HOME].test_with_resident(driver, |process| {
            (
                process.status.clone(),
                process.pending_trap.is_some(),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_purge_scan.is_some()),
                process.has_pending_observable_exit(),
                process.has_pending_fatal_exit(),
                process.has_pending_system_code_checks(),
                process.has_pending_process_liveness_barrier(),
            )
        });
        panic!(
            "soft-purge fixture driver did not complete: state={state:?}; {}",
            self.schedulers[CALLER_HOME].render_process_snapshot(),
        );
    }

    fn run_driver(&mut self, function: &str, args: Vec<Term>) -> OwnedTerm {
        let driver = self.start_driver(function, args);
        let (reason, value) = self.drive_until_terminal(&driver);
        assert!(
            matches!(reason, SchedulerExitReason::Normal),
            "soft-purge fixture driver exited abnormally: {reason:?}"
        );
        value
    }

    fn drive_caller_until_scan_parked(&mut self, driver: &DreamPid) {
        for _ in 0..DRIVE_BUDGET {
            let parked = self.schedulers[CALLER_HOME]
                .test_with_resident(driver, |process| {
                    (
                        process.status.clone(),
                        process
                            .rare_opt()
                            .is_some_and(|rare| rare.pending_purge_scan.is_some()),
                    )
                })
                .is_some_and(|(status, pending)| status == ProcessStatus::TrapWaiting && pending);
            if parked {
                return;
            }
            match self.schedulers[CALLER_HOME].run_one() {
                RunResult::Exited(pid, reason, _) if &pid == driver => {
                    panic!("soft purge exited before its CPC barrier: {reason:?}")
                }
                RunResult::Exception(pid, error) if &pid == driver => {
                    panic!("soft purge raised before its CPC barrier: {error:?}")
                }
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated before soft purge trapped")
                }
                _ => {}
            }
        }
        panic!("soft purge did not park on its CPC barrier");
    }

    fn drive_holder_until_internal_cpc_served(&mut self, before_reductions: u64) {
        for _ in 0..DRIVE_BUDGET {
            let served = self.schedulers[HOLDER_HOME]
                .test_with_resident(&self.holder, |process| {
                    !process.has_pending_internal_system_code_checks()
                        && process.reductions > before_reductions
                })
                .unwrap_or(false);
            if served {
                return;
            }
            match self.schedulers[HOLDER_HOME].run_one() {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while serving internal CPC")
                }
                _ => {}
            }
        }
        panic!("old-frame holder did not serve internal CPC");
    }

    fn drive_holder_until_absent(&mut self) {
        for _ in 0..DRIVE_BUDGET {
            if !self.schedulers[HOLDER_HOME].test_contains_resident(&self.holder) {
                return;
            }
            let _ = self.schedulers[HOLDER_HOME].run_one();
        }
        panic!("old-frame holder did not retire");
    }

    fn old_generation_is_present(&self) -> bool {
        self.schedulers[CALLER_HOME]
            .code_server()
            .entry(self.module_name.atom())
            .is_some_and(|entry| entry.old_module().is_some())
    }
}

fn assert_portable_atom(value: &OwnedTerm, expected: &str) {
    assert_eq!(
        value.as_portable_atom().map(|atom| atom.as_str()),
        Some(expected)
    );
}

#[test]
fn sibling_soft_purge_refuses_once_then_succeeds_with_exact_cpc_accounting() {
    let mut scenario = Scenario::new();
    let module_term = Term::Atom(scenario.module_name.atom().clone());
    let holder_term = Term::Pid(scenario.holder.to_erly());
    let before = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| process.reductions)
        .expect("holder remains resident");

    let first = scenario.start_driver("check", vec![module_term.clone()]);
    scenario.drive_caller_until_scan_parked(&first);
    let pre_service = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| {
            (
                process.has_pending_internal_system_code_checks(),
                process.has_pending_system_code_checks(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
                process.pending_introspect_is_empty(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::ResidentIntrospectSource),
                process.reductions,
            )
        })
        .expect("holder remains parked before its owner drains staging");
    assert_eq!(pre_service, (false, false, 0, true, 0, before));

    scenario.drive_holder_until_internal_cpc_served(before);
    let post_service = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| {
            (
                process.status.clone(),
                process.has_pending_internal_system_code_checks(),
                process.has_pending_system_code_checks(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
                process.pending_introspect_is_empty(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::ResidentIntrospectSource),
                process.reductions - before,
            )
        })
        .expect("CPC is observational and leaves its target alive");
    assert_eq!(
        post_service,
        (ProcessStatus::Waiting, false, false, 0, true, 0, 2),
        "owner-served CPC keeps the receive parked and charges only its exact scan"
    );
    assert!(scenario.old_generation_is_present());

    // The observational reply does not start another receive attempt. Drive
    // the original owner's cleanup turn and reject any holder bytecode slice;
    // the later real stop message remains responsible for resuming its frame.
    let cleanup = scenario.schedulers[HOLDER_HOME].run_one();
    assert!(
        !matches!(&cleanup,
            RunResult::Waiting(pid) | RunResult::Yielded(pid)
                | RunResult::Exited(pid, _, _) | RunResult::Exception(pid, _)
                if pid == &scenario.holder),
        "CPC cleanup must not dispatch the saved receive: {cleanup:?}"
    );
    assert!(
        !matches!(
            cleanup,
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_)
        ),
        "the CPC owner's cleanup preserves the node"
    );
    let post_repark = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| {
            (
                process.status.clone(),
                process.has_pending_internal_system_code_checks(),
                process.has_pending_system_code_checks(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
                process.pending_introspect_is_empty(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::ResidentIntrospectSource),
            )
        })
        .expect("the same old-frame holder survives observational cleanup");
    assert_eq!(
        post_repark,
        (ProcessStatus::Waiting, false, false, 0, true, 0)
    );
    assert_eq!(
        scenario.schedulers[HOLDER_HOME]
            .test_with_resident(&scenario.holder, |process| process.reductions - before),
        Some(2),
        "cleanup spends no receive-fetch or holder bytecode reductions"
    );
    assert!(scenario.old_generation_is_present());

    let (reason, first_value) = scenario.drive_until_terminal(&first);
    assert!(matches!(reason, SchedulerExitReason::Normal));
    assert_portable_atom(&first_value, "false");
    assert!(scenario.old_generation_is_present());

    let stopped = scenario.run_driver("stop", vec![holder_term]);
    assert_portable_atom(&stopped, "stop");
    scenario.drive_holder_until_absent();

    let second = scenario.run_driver("check", vec![module_term]);
    assert_portable_atom(&second, "true");
    assert!(
        !scenario.old_generation_is_present(),
        "the second body removes the old generation exactly once"
    );
}

#[test]
fn trapped_exit_converts_without_resuming_the_soft_purge_barrier() {
    let mut scenario = Scenario::new();
    let module_term = Term::Atom(scenario.module_name.atom().clone());
    let driver = scenario.start_driver("check_trap_exit", vec![module_term.clone()]);
    scenario.drive_caller_until_scan_parked(&driver);

    let routed =
        scenario.schedulers[HOLDER_HOME].test_try_route_cross_sched(CrossSchedSignal::Exit {
            target: driver.clone(),
            from: scenario.holder.clone(),
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("boom")),
            link_exit: false,
            priority: false,
        });
    assert!(routed, "the exit reaches the trapped caller's exact home");
    let _ = scenario.schedulers[CALLER_HOME].run_one();
    let preserved = scenario.schedulers[CALLER_HOME]
        .test_with_resident(&driver, |process| {
            (
                process.status.clone(),
                process.flags.trap_exit,
                process.has_pending_observable_exit(),
                process.has_pending_fatal_exit(),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.pending_purge_scan.is_some()),
                process.inbox.message_len(),
                process.inbox.has_unscanned_message(),
            )
        })
        .expect("the trapped exit cannot cancel the live purge barrier");
    assert_eq!(
        preserved,
        (
            ProcessStatus::TrapWaiting,
            true,
            false,
            false,
            true,
            1,
            true
        ),
        "the original exit converts to one unread message while the purge continuation stays parked"
    );

    let before = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| process.reductions)
        .expect("holder remains resident");
    scenario.drive_holder_until_internal_cpc_served(before);
    assert_eq!(
        scenario.schedulers[HOLDER_HOME]
            .test_with_resident(&scenario.holder, |process| process.reductions - before)
            .expect("holder survives the observational CPC"),
        2,
        "the preserved exit must not replay the purge body or its current-PC scan"
    );
    let (reason, value) = scenario.drive_until_terminal(&driver);
    assert!(
        matches!(reason, SchedulerExitReason::Normal),
        "the trap_exit caller survives its converted EXIT: {reason:?}"
    );
    assert_portable_atom(&value, "trapped_false");
    assert!(!scenario.schedulers[CALLER_HOME].test_contains_resident(&driver));
    assert!(scenario.old_generation_is_present());

    let retry = scenario.run_driver("check", vec![module_term]);
    assert_portable_atom(&retry, "false");
}
