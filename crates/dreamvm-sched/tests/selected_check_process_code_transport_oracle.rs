//! Real-BEAM selected `check_process_code` system-task convergence oracle.
//!
//! A holder on scheduler 1 parks with live continuations into the old module
//! generation. A caller on scheduler 0 executes the fixture's real
//! `erlang:check_process_code/2` BIF. The selected runtime must route that work
//! as `SystemTaskKind::CheckProcessCode`, answer `true`, and clear the target's
//! pending code-check roots. An ordinary BEAM send then releases the holder;
//! the same request against the dead pid must converge to `false`.
//!
//! OTP 29.0.5 authorities are `erts_internal:request_system_task/3` and
//! `erl_process.c::execute_sys_tasks`, whose CPC arm invokes
//! `erts_check_process_code`. CPC is deliberately not process introspection.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::{ProcessExecutionRootKind, ProcessStatus, RegName, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason, SchedulerSet};
use dreamvm_term::{AtomIndex, OwnedTerm, Pid as DreamPid, VmIdentityDomain};

use erly_etf::Term;

const CALLER_HOME: usize = 0;
const HOLDER_HOME: usize = 1;
const DRIVE_BUDGET: usize = 5_000;

type LocalPidKey = (u32, u32);
type Placement = Arc<Mutex<HashMap<LocalPidKey, usize>>>;

fn local_pid_key(pid: &DreamPid, domain: &VmIdentityDomain) -> LocalPidKey {
    pid.local_parts(domain)
        .expect("the CPC placement table contains only local pids")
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
                    // The BEAM-spawned holder is born while its bootstrap is
                    // executing on scheduler 1. Record its exact pid below.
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
                        RunResult::Exception(pid, error) => reject_peer_exception(&pid, &error),
                        RunResult::Exited(pid, reason, _)
                            if !matches!(reason, SchedulerExitReason::Normal) =>
                        {
                            panic!("bootstrap peer {pid:?} exited {reason:?}")
                        }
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

        eprintln!(
            "old-frame holder before v2: {}",
            schedulers[HOLDER_HOME].render_process_snapshot()
        );

        // A distinct real lowering is the new generation. Exact Arc identity,
        // not source equality, defines the old frame held by the worker.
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

    fn run_driver(&mut self, function: &str, args: Vec<Term>) -> OwnedTerm {
        let function = self.schedulers[CALLER_HOME]
            .atom_table()
            .intern(function)
            .expect("intern fixture driver");
        let entry = self.schedulers[CALLER_HOME]
            .prepare_selected_direct_entry(function, &args)
            .expect("prepare CPC arguments");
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

        for _ in 0..DRIVE_BUDGET {
            for scheduler in &mut self.schedulers {
                match scheduler.run_one() {
                    RunResult::Exited(pid, reason, value) if pid == driver => {
                        assert!(
                            matches!(&reason, SchedulerExitReason::Normal),
                            "CPC fixture driver exited abnormally: {reason:?}"
                        );
                        return value;
                    }
                    RunResult::Exception(pid, error) => reject_peer_exception(&pid, &error),
                    RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                        panic!("node terminated while driving CPC fixture")
                    }
                    _ => {}
                }
            }
        }
        panic!("CPC fixture driver did not complete");
    }

    fn drive_holder_until_absent(&mut self) {
        for _ in 0..DRIVE_BUDGET {
            if !self.schedulers[HOLDER_HOME].test_contains_resident(&self.holder) {
                return;
            }
            match self.schedulers[HOLDER_HOME].run_one() {
                RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                    panic!("node terminated while releasing old-frame holder")
                }
                _ => {}
            }
        }
        panic!("old-frame holder did not retire");
    }
}

fn assert_portable_atom(value: &OwnedTerm, expected: &str) {
    assert_eq!(
        value.as_portable_atom().map(|atom| atom.as_str()),
        Some(expected)
    );
}

#[test]
fn sibling_cpc_true_converges_to_dead_target_false_without_introspection_roots() {
    let mut scenario = Scenario::new();
    let holder_term = Term::Pid(scenario.holder.to_erly());
    let module_term = Term::Atom(scenario.module_name.atom().clone());

    let live = scenario.run_driver("check_cpc", vec![holder_term.clone(), module_term.clone()]);
    assert_portable_atom(&live, "true");
    let target_state = scenario.schedulers[HOLDER_HOME]
        .test_with_resident(&scenario.holder, |process| {
            (
                process.status.clone(),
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
        .expect("CPC is observational and leaves its target alive");
    assert_eq!(
        target_state,
        (ProcessStatus::Waiting, false, 0, true, 0),
        "the selected CPC system task commits its roots without entering introspection"
    );

    let stopped = scenario.run_driver("stop", vec![holder_term.clone()]);
    assert_portable_atom(&stopped, "stop");
    scenario.drive_holder_until_absent();

    let dead = scenario.run_driver("check_cpc", vec![holder_term, module_term]);
    assert_portable_atom(&dead, "false");
}
