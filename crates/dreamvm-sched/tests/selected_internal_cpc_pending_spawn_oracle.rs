#![cfg(feature = "beam")]

//! PendingSpawn lifecycle oracle for selected internal system-task CPC.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::{
    ProcessExecutionRootKind, ProcessStatus, ResolvedPidRouteState, SpawnIntent, SpawnOpts,
};
use dreamvm_sched::{CrossSchedSignal, RunResult, Scheduler, SchedulerSet};
use dreamvm_term::{AtomIndex, OwnedTerm, Pid as DreamPid};

const DRIVE_BUDGET: usize = 5_000;

fn load_fixture(scheduler: &mut Scheduler) -> AtomIndex {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("purge_live_frame"))
        .expect("parse purge_live_frame.beam");
    let module = lower(&repr, &BifTable::new()).expect("lower purge live-frame fixture");
    let name = scheduler
        .atom_table()
        .intern(
            module
                .atom(module.name)
                .expect("module name belongs to its portable atom image")
                .as_str(),
        )
        .expect("qualify fixture module in this VM");
    scheduler
        .activate_portable_module(Arc::new(module))
        .expect("publish the fixture through joined activation");
    name
}

fn pending_park(scheduler: &mut Scheduler, module: &AtomIndex) -> DreamPid {
    let function = scheduler.atom_table().intern("park").expect("intern park");
    scheduler
        .test_admit_pending_beam(
            SpawnOpts::default(),
            SpawnIntent::Mfa {
                module: module.clone(),
                function,
                args: Vec::new(),
            },
        )
        .expect("pending BEAM child admission")
}

fn drive_until(
    scheduler: &mut Scheduler,
    mut done: impl FnMut(&mut Scheduler) -> bool,
    purpose: &str,
    failure_context: impl FnOnce(&Scheduler) -> String,
) {
    for _ in 0..DRIVE_BUDGET {
        if done(scheduler) {
            return;
        }
        match scheduler.run_one() {
            RunResult::NodeTerminated(_) | RunResult::HaltRequested(_) => {
                panic!("node terminated while {purpose}")
            }
            RunResult::Drained => {
                // Retained owner-exit and Service retries share the canonical
                // scheduler deadline. Wait for it before polling the empty queue.
                if let Some(until_timer) = scheduler.time_until_next_timer() {
                    let wait_ms = until_timer.as_millis().min(10) as u64;
                    if wait_ms != 0 {
                        scheduler.park_for_io_public(wait_ms);
                    }
                }
            }
            _ => {}
        }
    }
    panic!(
        "scheduler did not converge while {purpose}: {}",
        failure_context(scheduler)
    );
}

#[test]
fn internal_cpc_remains_unresolved_until_pending_spawn_activates_once() {
    std::thread::Builder::new()
        .name("pending-spawn-internal-cpc".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(internal_cpc_remains_unresolved_until_pending_spawn_activates_once_on_beam_stack)
        .expect("spawn production-sized BEAM driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

fn internal_cpc_remains_unresolved_until_pending_spawn_activates_once_on_beam_stack() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let module = load_fixture(&mut scheduler);
    // Sibling wiring installs the stable routing directory. The deterministic
    // resolver keeps this oracle's requester and pending child on home zero;
    // the retained sibling owns no process or signal in these local cases.
    let mut schedulers =
        SchedulerSet::build_with_home_of(scheduler, 2, Arc::new(|_| 0)).into_schedulers();
    let mut scheduler = schedulers.remove(0);
    let requester = scheduler.test_admit_resident(SpawnOpts::default());
    let target = pending_park(&mut scheduler, &module);
    assert!(matches!(
        scheduler
            .test_resolve_resident_route(&target)
            .expect("PendingSpawn has a stable route")
            .state(),
        ResolvedPidRouteState::PendingSpawn { home: 0 }
    ));

    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.pending_signal_len()),
        Some(0),
        "pending child admission itself publishes no signal"
    );
    let wait = scheduler
        .test_with_resident_ops(|residents| {
            residents.request_internal_system_code_check(&requester, &target, module.clone())
        })
        .expect("the two stable routes preflight internal CPC");
    assert!(!wait.is_ready());
    let pending = scheduler
        .test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.pending_signal_len(),
                process.has_pending_internal_system_code_checks(),
                process.has_pending_system_code_checks(),
                process
                    .execution_root_counts()
                    .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
                process.reductions,
            )
        })
        .expect("the PendingSpawn target remains seated");
    assert_eq!(pending, (ProcessStatus::Created, 1, false, false, 0, 0));
    // The accepted rootless InternalSystemTask is counted by pending_signal_len
    // before the owner folds it into the selected code-check task queue.

    drive_until(
        &mut scheduler,
        |scheduler| wait.is_ready() && scheduler.test_contains_resident(&target),
        "activating and serving PendingSpawn internal CPC",
        |scheduler| {
            let state = scheduler.test_with_resident(&target, |process| {
                (
                    process.status.clone(),
                    process.pending_signal_len(),
                    process.has_pending_internal_system_code_checks(),
                    process.has_pending_system_code_checks(),
                    process.has_pending_owner_exit_reason(),
                )
            });
            let route = scheduler.test_resolve_resident_route(&target);
            format!(
                "wait_ready={} target_state={state:?} route={route:?}",
                wait.is_ready()
            )
        },
    );
    assert_eq!(wait.result(), Some(false));
    assert!(matches!(
        scheduler
            .test_resolve_resident_route(&target)
            .expect("the activated target retains its route")
            .state(),
        ResolvedPidRouteState::Active { home: 0 }
    ));
    // park/0 reaches an empty receive before it waits. OTP-29.0.5
    // erl_proc_sig_queue.c::erts_proc_sig_receive_helper charges four for
    // that fetch, separately from the one no-old-generation CPC lookup.
    let parked_reductions = 4 + u64::from(dreamvm_interp::process_code_lookup_reductions());
    let active = scheduler
        .test_with_resident(&target, |process| {
            (
                process.status.clone(),
                process.pending_signal_len(),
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
        .expect("internal CPC leaves its activated target alive");
    assert_eq!(
        active,
        (
            ProcessStatus::Waiting,
            0,
            false,
            false,
            0,
            true,
            0,
            parked_reductions
        ),
        "one empty receive fetch and one CPC lookup leave no rooted task"
    );

    for _ in 0..4 {
        let _ = scheduler.run_one();
    }
    assert_eq!(wait.result(), Some(false));
    assert_eq!(
        scheduler
            .test_with_resident(&target, |process| process.reductions)
            .expect("the activated target remains parked"),
        parked_reductions,
        "receive entry and internal CPC service each commit once"
    );
}

#[test]
fn exit_before_activation_settles_internal_cpc_false_and_cleans_all_holders() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let module = load_fixture(&mut scheduler);
    // Sibling wiring installs the stable routing directory. The deterministic
    // resolver keeps this oracle's requester and pending child on home zero;
    // the retained sibling owns no process or signal in these local cases.
    let mut schedulers =
        SchedulerSet::build_with_home_of(scheduler, 2, Arc::new(|_| 0)).into_schedulers();
    let mut scheduler = schedulers.remove(0);
    let requester = scheduler.test_admit_resident(SpawnOpts::default());
    let target = pending_park(&mut scheduler, &module);
    let resident_count_with_target = scheduler.test_resident_count();

    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Exit {
            target: target.clone(),
            from: requester.clone(),
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
            link_exit: false,
            priority: false,
        });
    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.pending_signal_len()),
        Some(0),
        "pending child admission itself publishes no signal"
    );
    let wait = scheduler
        .test_with_resident_ops(|residents| {
            residents.request_internal_system_code_check(&requester, &target, module.clone())
        })
        .expect("the PendingSpawn route accepts a later internal CPC");
    assert!(!wait.is_ready());
    assert!(matches!(
        scheduler
            .test_resolve_resident_route(&target)
            .expect("the child remains PendingSpawn before the owner runs")
            .state(),
        ResolvedPidRouteState::PendingSpawn { home: 0 }
    ));
    assert_eq!(
        scheduler
            .test_with_resident(&target, |process| {
                (
                    process.pending_signal_len(),
                    process.has_pending_internal_system_code_checks(),
                    process
                        .execution_root_counts()
                        .get(ProcessExecutionRootKind::PendingSystemCodeCheckRequestId),
                )
            })
            .expect("the owner has not consumed either ingress source"),
        (1, false, 0),
        "only CPC has reached accepted arrival; the queued exit has not been drained"
    );

    drive_until(
        &mut scheduler,
        |scheduler| wait.is_ready() && !scheduler.test_contains_resident(&target),
        "closing an exit-before-activation target",
        |scheduler| {
            let state = scheduler.test_with_resident(&target, |process| {
                (
                    process.status.clone(),
                    process.pending_signal_len(),
                    process.has_pending_internal_system_code_checks(),
                    process.has_pending_system_code_checks(),
                    process.has_pending_owner_exit_reason(),
                )
            });
            let route = scheduler.test_resolve_resident_route(&target);
            format!(
                "wait_ready={} target_state={state:?} route={route:?}",
                wait.is_ready()
            )
        },
    );
    assert_eq!(
        wait.result(),
        Some(false),
        "owner exit settles the unserved internal CPC through caller ingress"
    );
    assert_eq!(
        scheduler.test_resident_count(),
        resident_count_with_target - 1
    );
    assert!(scheduler.test_resolve_resident_route(&target).is_err());
    assert!(
        matches!(scheduler.run_one(), RunResult::Drained),
        "closing the pending child leaves no runnable or service work"
    );

    let requester_state = scheduler
        .test_with_resident(&requester, |process| {
            (
                process.pending_signal_len(),
                process.has_pending_selected_system_tasks(),
                process.pending_introspect_is_empty(),
                process.execution_root_counts().total(),
            )
        })
        .expect("the caller remains alive after folding the false reply");
    assert_eq!(requester_state, (0, false, true, 0));
}
