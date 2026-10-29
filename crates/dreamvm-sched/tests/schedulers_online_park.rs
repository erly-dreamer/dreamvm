#![cfg(feature = "beam")]

//! Offline physical owners drain original control and evacuation custody.
//!
//! Unbound ordinary BEAM owners move to an online physical home before their
//! next opcode. Explicitly bound residents retain their original seats until
//! that home is online again. Timers and ingress retain their original owners.

use std::sync::atomic::Ordering;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::lower;
use dreamvm_process::ProcessStatus;
use dreamvm_resources::{DistEvent, OwnedMessageEnvelope, SelectedMessageFrom, StagedToken};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerSet, SpawnOpts};
use dreamvm_term::OwnedTerm;

fn on_beam_stack(name: &str, run: fn()) {
    let outcome = std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn BEAM interpreter thread")
        .join();
    if let Err(incident) = outcome {
        std::panic::resume_unwind(incident);
    }
}

fn spawn_fixture(
    scheduler: &mut Scheduler,
    fixture: &str,
    entry: &str,
    args: Vec<OwnedTerm>,
) -> dreamvm_term::Pid {
    spawn_fixture_with_opts(scheduler, fixture, entry, args, SpawnOpts::default())
}

fn spawn_fixture_with_opts(
    scheduler: &mut Scheduler,
    fixture: &str,
    entry: &str,
    args: Vec<OwnedTerm>,
    opts: SpawnOpts,
) -> dreamvm_term::Pid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .expect("parse committed fixture");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower committed fixture");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate committed fixture");
    let function = scheduler.atom_table().intern(entry).expect("entry atom");
    scheduler.spawn_activated_module(module, EntryPoint { function, args }, opts)
}

fn spawn_parked_receiver(scheduler: &mut Scheduler) -> dreamvm_term::Pid {
    let pid = spawn_fixture(
        scheduler,
        "selected_send_destinations",
        "receive_one",
        vec![],
    );
    for _ in 0..16 {
        if matches!(scheduler.run_one(), RunResult::Drained) {
            break;
        }
    }
    assert_eq!(
        scheduler
            .test_with_resident(&pid, |process| process.status.clone())
            .expect("receiver remains resident"),
        ProcessStatus::Waiting
    );
    pid
}

fn build_schedulers(count: usize) -> Vec<Scheduler> {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    SchedulerSet::build(primary, count).into_schedulers()
}

fn set_online(scheduler: &Scheduler, count: usize) {
    scheduler
        .vm_registries()
        .online_schedulers
        .store(count, Ordering::Relaxed);
}

#[test]
fn offline_unbound_owner_moves_before_ordinary_dispatch() {
    on_beam_stack(
        "offline_unbound_owner_moves_before_ordinary_dispatch",
        offline_unbound_owner_moves_before_ordinary_dispatch_on_stack,
    );
}

fn offline_unbound_owner_moves_before_ordinary_dispatch_on_stack() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_fixture(&mut schedulers[1], "signal_drain_sites", "spin", vec![]);
    assert_eq!(
        schedulers[1].test_with_resident(&pid, |p| p.reductions),
        Some(0)
    );
    set_online(&schedulers[0], 1);
    for _ in 0..64 {
        for scheduler in &mut schedulers {
            let _ = scheduler.run_one();
        }
        if schedulers[0]
            .test_with_resident(&pid, |p| p.reductions)
            .is_some_and(|n| n > 0)
            && !schedulers[1].test_contains_resident(&pid)
        {
            break;
        }
    }
    assert!(
        schedulers[0]
            .test_with_resident(&pid, |p| p.reductions)
            .is_some_and(|n| n > 0)
    );
    assert!(!schedulers[1].test_contains_resident(&pid));
    assert_eq!(
        schedulers[0].test_with_resident(&pid, |p| p.scheduler_binding()),
        Some(None)
    );
}

#[test]
fn offline_bound_owner_suspends_until_original_home_returns() {
    on_beam_stack(
        "offline_bound_owner_suspends_until_original_home_returns",
        offline_bound_owner_suspends_until_original_home_returns_on_stack,
    );
}

fn offline_bound_owner_suspends_until_original_home_returns_on_stack() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_fixture_with_opts(
        &mut schedulers[1],
        "signal_drain_sites",
        "spin",
        vec![],
        SpawnOpts {
            scheduler_binding: core::num::NonZeroUsize::new(2),
            ..SpawnOpts::default()
        },
    );
    set_online(&schedulers[0], 1);
    for _ in 0..16 {
        for scheduler in &mut schedulers {
            let _ = scheduler.run_one();
        }
    }
    assert_eq!(
        schedulers[1].test_with_resident(&pid, |p| p.reductions),
        Some(0)
    );
    assert!(!schedulers[0].test_contains_resident(&pid));
    set_online(&schedulers[0], 2);
    for _ in 0..16 {
        let _ = schedulers[1].run_one();
    }
    assert!(
        schedulers[1]
            .test_with_resident(&pid, |p| p.reductions)
            .is_some_and(|n| n > 0)
    );
    assert_eq!(
        schedulers[1].test_with_resident(&pid, |p| p.scheduler_binding()),
        Some(Some(2))
    );
    assert!(!schedulers[0].test_contains_resident(&pid));
}

#[test]
fn empty_reported_offline_owner_drains_and_online_readback_changes() {
    on_beam_stack(
        "empty_reported_offline_owner_drains_and_online_readback_changes",
        empty_reported_offline_owner_drains_and_online_readback_changes_on_stack,
    );
}

fn empty_reported_offline_owner_drains_and_online_readback_changes_on_stack() {
    let mut schedulers = build_schedulers(2);
    set_online(&schedulers[0], 1);
    assert!(!schedulers[1].is_online());
    assert!(matches!(schedulers[1].run_one(), RunResult::Drained));

    set_online(&schedulers[0], 2);
    assert!(schedulers[1].is_online());
    let pid = spawn_fixture(&mut schedulers[1], "signal_drain_sites", "spin", vec![]);
    for _ in 0..8 {
        let _ = schedulers[1].run_one();
    }
    assert!(
        schedulers[1]
            .test_with_resident(&pid, |process| process.reductions)
            .expect("reported-online scheduler retains its resident")
            > 0
    );
}

#[test]
fn reported_offline_owner_drains_due_timer_for_waiting_resident() {
    on_beam_stack(
        "reported_offline_owner_drains_due_timer_for_waiting_resident",
        reported_offline_owner_drains_due_timer_for_waiting_resident_on_stack,
    );
}

fn reported_offline_owner_drains_due_timer_for_waiting_resident_on_stack() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_parked_receiver(&mut schedulers[1]);
    set_online(&schedulers[0], 1);

    let reference = schedulers[1]
        .vm_identity_domain()
        .mint_ref([73, 0, 0])
        .expect("VM-qualified timer reference");
    schedulers[1]
        .host_op_sender()
        .send_selected_native_timer_source(
            pid.clone(),
            reference,
            dreamvm_node_substrate::SelectedNativeTimerDestination::Pid(pid.clone()),
            0,
            dreamvm_node_substrate::SelectedHostSendSource::from_typed(73_i64),
            false,
            false,
            None,
        )
        .unwrap_or_else(|_| panic!("arm exact resident timer source"));

    let mut exited = false;
    for _ in 0..8 {
        for scheduler in &mut schedulers {
            if matches!(scheduler.run_one(), RunResult::Exited(ref p, _, _) if p == &pid) {
                exited = true;
                break;
            }
        }
        if exited {
            break;
        }
    }
    assert!(
        exited,
        "the original timer owner must fire and the online resident must receive"
    );
}

#[test]
fn reported_offline_owner_drains_distribution_ingress_for_waiting_resident() {
    on_beam_stack(
        "reported_offline_owner_drains_distribution_ingress_for_waiting_resident",
        reported_offline_owner_drains_distribution_ingress_for_waiting_resident_on_stack,
    );
}

fn reported_offline_owner_drains_distribution_ingress_for_waiting_resident_on_stack() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_parked_receiver(&mut schedulers[1]);
    set_online(&schedulers[0], 1);
    schedulers[1].dist_inbox_sender().push(DistEvent::Send {
        to: pid.clone(),
        message: OwnedMessageEnvelope::new(
            OwnedTerm::portable_small(91).expect("portable distribution payload"),
            StagedToken::Preserve,
            false,
            SelectedMessageFrom::Process(pid.clone()),
        ),
    });

    let mut returned = None;
    for _ in 0..8 {
        for scheduler in &mut schedulers {
            if let RunResult::Exited(exited, _, value) = scheduler.run_one()
                && exited == pid
            {
                returned = Some(value);
                break;
            }
        }
        if returned.is_some() {
            break;
        }
    }
    assert!(
        returned.as_ref().and_then(OwnedTerm::as_portable_small) == Some(91),
        "the original ingress owner must deliver to the evacuated online target"
    );
}

#[test]
fn reported_offline_resident_can_admit_an_online_child() {
    on_beam_stack(
        "reported_offline_resident_can_admit_an_online_child",
        reported_offline_resident_can_admit_an_online_child_on_stack,
    );
}

fn reported_offline_resident_can_admit_an_online_child_on_stack() {
    let mut schedulers = build_schedulers(2);
    let repr =
        dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("fairness_spawn_burst"))
            .expect("parse fairness_spawn_burst");
    let module = lower(&repr, &BifTable::new()).expect("lower fairness_spawn_burst");
    let module = schedulers[1]
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("spawn burst fixture activates");
    let baseline: Vec<_> = schedulers
        .iter()
        .flat_map(|scheduler| scheduler.test_resident_pids())
        .collect();
    let function = schedulers[1]
        .atom_table()
        .intern("run")
        .expect("intern run");
    let parent = schedulers[1].spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![OwnedTerm::portable_small(1).expect("portable spawn count")],
        },
        SpawnOpts::default(),
    );
    set_online(&schedulers[0], 1);

    let mut children = Vec::new();
    for _ in 0..64 {
        for scheduler in &mut schedulers {
            let _ = scheduler.run_one();
        }
        children = schedulers
            .iter()
            .flat_map(|scheduler| scheduler.test_resident_pids())
            .filter(|pid| !baseline.contains(pid) && pid != &parent)
            .collect();
        // Publication precedes the original parent acknowledgement. Drive
        // that same handshake until the admitted child has its active Task.
        if !children.is_empty() && children.iter().all(|child| schedulers[0].has_task(child)) {
            break;
        }
    }
    assert!(
        !children.is_empty(),
        "the evacuated parent's real BEAM slice must admit its child"
    );
    for child in children {
        assert!(schedulers[0].test_contains_resident(&child));
        assert!(schedulers[0].has_task(&child));
        assert!(!schedulers[1].test_contains_resident(&child));
    }
}

fn assert_binding_fixture(entry: &str, callers: usize) {
    let mut schedulers = build_schedulers(2);
    let mut pending: Vec<_> = (0..callers)
        .map(|_| spawn_fixture(&mut schedulers[0], "scheduler_binding_probe", entry, vec![]))
        .collect();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    loop {
        for scheduler in &mut schedulers {
            if let RunResult::Exited(exited, reason, value) = scheduler.run_one()
                && let Some(index) = pending.iter().position(|pid| *pid == exited)
            {
                assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
                assert_eq!(
                    value.as_portable_atom().map(|atom| atom.as_str()),
                    Some("true")
                );
                pending.remove(index);
                if pending.is_empty() {
                    return;
                }
            }
        }
        assert!(
            std::time::Instant::now() < deadline,
            "binding fixture {entry} did not finish"
        );
    }
}

#[test]
fn selected_binding_moves_original_roots_and_continuation() {
    on_beam_stack("selected-binding-roundtrip", || {
        assert_binding_fixture("roundtrip", 2)
    });
}

#[test]
fn selected_binding_rejects_invalid_values_without_mutation() {
    on_beam_stack("selected-binding-invalid", || {
        assert_binding_fixture("invalid", 1)
    });
}

#[test]
fn selected_binding_to_offline_home_waits_before_returning() {
    on_beam_stack("selected-binding-offline", || {
        let mut schedulers = build_schedulers(2);
        set_online(&schedulers[0], 1);
        let pid = spawn_fixture(
            &mut schedulers[0],
            "scheduler_binding_probe",
            "offline",
            vec![],
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            for scheduler in &mut schedulers {
                assert!(
                    !matches!(scheduler.run_one(), RunResult::Exited(ref exited, _, _) if exited == &pid)
                );
            }
            if schedulers[1].test_with_resident(&pid, |process| process.scheduler_binding())
                == Some(Some(2))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "original caller never reached its offline home"
            );
        }
        assert!(!schedulers[0].test_contains_resident(&pid));
        let reductions = schedulers[1]
            .test_with_resident(&pid, |process| process.reductions)
            .unwrap();
        for _ in 0..16 {
            for scheduler in &mut schedulers {
                assert!(
                    !matches!(scheduler.run_one(), RunResult::Exited(ref exited, _, _) if exited == &pid)
                );
            }
        }
        assert_eq!(
            schedulers[1].test_with_resident(&pid, |process| process.reductions),
            Some(reductions)
        );
        set_online(&schedulers[0], 2);
        loop {
            for (home, scheduler) in schedulers.iter_mut().enumerate() {
                if let RunResult::Exited(exited, reason, value) = scheduler.run_one()
                    && exited == pid
                {
                    assert_eq!(home, 1);
                    assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
                    assert_eq!(value.as_portable_small(), Some(2));
                    return;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "original bound continuation never resumed"
            );
        }
    });
}

#[test]
fn selected_binding_refuses_cross_home_with_parked_fiber_ancestor() {
    on_beam_stack("selected-binding-fiber-affinity", || {
        let mut schedulers = build_schedulers(2);
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
            "scheduler_binding_probe",
        ))
        .unwrap();
        let module = lower(
            &repr,
            schedulers[0].arc_environment().bifs.bif_table.as_ref(),
        )
        .unwrap();
        schedulers[0]
            .activate_portable_module(std::sync::Arc::new(module))
            .unwrap();
        let body = |fiber: &mut dreamvm_fiber::Fiber| {
            let original = fiber.self_pid();
            let thread = std::thread::current().id();
            let result = fiber
                .apply_caught(
                    erly_symbols::Atom::known("scheduler_binding_probe"),
                    erly_symbols::Atom::known("affinity"),
                    vec![],
                )
                .expect("refusal preserves the original fiber continuation");
            assert_eq!(
                result.as_portable_atom().map(|atom| atom.as_str()),
                Some("true")
            );
            assert_eq!(fiber.self_pid(), original);
            assert_eq!(std::thread::current().id(), thread);
            dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_owned(result))
        };
        let future = dreamvm_fiber::FiberFuture::from_body(
            dreamvm_fiber::FiberBuild {
                label: "binding-affinity".into(),
                stack_bytes: dreamvm_fiber::DEFAULT_STACK_BYTES,
                on_init_ack: None,
                on_pre_ack_fault: None,
            },
            body,
        )
        .unwrap();
        let pid = dreamvm_sched::fiber::spawn_fiber(&mut schedulers[0], future);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            for (home, scheduler) in schedulers.iter_mut().enumerate() {
                if let RunResult::Exited(exited, reason, _) = scheduler.run_one()
                    && exited == pid
                {
                    assert_eq!(home, 0);
                    assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
                    return;
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "original fiber did not retire"
            );
        }
    });
}

#[test]
fn closing_binding_nomination_releases_the_next_original_caller() {
    on_beam_stack("selected-binding-closing-nomination", || {
        let mut schedulers = build_schedulers(2);
        let departing = spawn_fixture(
            &mut schedulers[0],
            "scheduler_binding_probe",
            "offline",
            vec![],
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        // Drive only the source. Observe the committed binding while its
        // original body is still seated, before the movement consumer runs.
        loop {
            assert!(
                !matches!(schedulers[0].run_one(), RunResult::Exited(ref pid, _, _) if pid == &departing)
            );
            if schedulers[0].test_with_resident(&departing, |process| process.scheduler_binding())
                == Some(Some(2))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "original binding was not nominated"
            );
        }
        schedulers[0].terminate_process(&departing, dreamvm_process::ExitReason::Kill);
        let following = spawn_fixture(
            &mut schedulers[0],
            "scheduler_binding_probe",
            "roundtrip",
            vec![],
        );
        let mut returned = false;
        loop {
            for scheduler in &mut schedulers {
                if let RunResult::Exited(pid, reason, value) = scheduler.run_one() {
                    if pid == departing {
                        let dreamvm_sched::SchedulerExitReason::Abnormal(reason) = reason else {
                            panic!("the original nomination must retain its kill terminal")
                        };
                        assert_eq!(
                            reason.as_portable_atom().map(|atom| atom.as_str()),
                            Some("killed")
                        );
                    } else if pid == following {
                        assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
                        assert_eq!(
                            value.as_portable_atom().map(|atom| atom.as_str()),
                            Some("true")
                        );
                        returned = true;
                    }
                }
            }
            if returned
                && schedulers
                    .iter()
                    .all(|owner| !owner.test_contains_resident(&departing))
            {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "terminal nomination blocked the next original caller"
            );
        }
    });
}

#[test]
fn drain_halt_retires_binding_nominations_before_handoff() {
    on_beam_stack("selected-binding-halt-nomination", || {
        let mut schedulers = build_schedulers(2);
        let pid = spawn_fixture(
            &mut schedulers[0],
            "scheduler_binding_probe",
            "offline",
            vec![],
        );
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let _ = schedulers[0].run_one();
            if schedulers[0].test_with_resident(&pid, |process| process.scheduler_binding())
                == Some(Some(2))
            {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "original binding was not nominated"
            );
        }
        assert!(schedulers[0].request_global_halt(17, dreamvm_sched::HaltKind::Drain));
        loop {
            for (home, scheduler) in schedulers.iter_mut().enumerate() {
                match scheduler.run_one() {
                    RunResult::HaltRequested(code) if home == 0 => {
                        assert_eq!(code, 17);
                        return;
                    }
                    RunResult::Exited(exited, reason, _) if exited == pid => {
                        assert!(!matches!(
                            reason,
                            dreamvm_sched::SchedulerExitReason::Normal
                        ));
                    }
                    _ => {}
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "queued binding blocked original drain halt"
            );
        }
    });
}
