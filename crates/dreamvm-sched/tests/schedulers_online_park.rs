//! `schedulers_online` is reporting-only under pinned residency.
//!
//! A physical worker above the reported online count still owns and fully
//! drives its residents, timers, distribution ingress, and fresh children. It
//! does not evacuate that work or pull work from a sibling. An empty worker
//! reports `Drained` and follows the ordinary bounded park path.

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
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .expect("parse committed fixture");
    let module = lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower committed fixture");
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate committed fixture");
    let function = scheduler.atom_table().intern(entry).expect("entry atom");
    scheduler.spawn_activated_module(module, EntryPoint { function, args }, SpawnOpts::default())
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
fn reported_offline_owner_runs_pinned_runnable_residue() {
    on_beam_stack(
        "reported_offline_owner_runs_pinned_runnable_residue",
        reported_offline_owner_runs_pinned_runnable_residue_on_stack,
    );
}

fn reported_offline_owner_runs_pinned_runnable_residue_on_stack() {
    let mut schedulers = build_schedulers(2);
    let pid = spawn_fixture(&mut schedulers[1], "signal_drain_sites", "spin", vec![]);

    set_online(&schedulers[0], 1);
    assert!(!schedulers[1].is_online());
    assert!(schedulers[1].test_contains_resident(&pid));
    assert!(!schedulers[0].test_contains_resident(&pid));

    for _ in 0..8 {
        let _ = schedulers[1].run_one();
    }

    let reductions = schedulers[1]
        .test_with_resident(&pid, |process| process.reductions)
        .expect("reported-offline owner retains its admitted resident");
    assert!(
        reductions > 0,
        "pinned runnable residue must make progress on its reported-offline owner"
    );
    assert!(
        !schedulers[0].test_contains_resident(&pid),
        "online-count reporting must not transfer the resident to a sibling"
    );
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
        if matches!(schedulers[1].run_one(), RunResult::Exited(ref p, _, _) if p == &pid) {
            exited = true;
            break;
        }
    }
    assert!(exited, "a reported-offline owner must fire its due timer");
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
        if let RunResult::Exited(exited, _, value) = schedulers[1].run_one()
            && exited == pid
        {
            returned = Some(value);
            break;
        }
    }
    assert!(
        returned.as_ref().and_then(OwnedTerm::as_portable_small) == Some(91),
        "a reported-offline owner must drain distribution ingress and run the target"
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
        "the reported-offline parent's real BEAM slice must admit its child"
    );
    for child in children {
        assert!(schedulers[0].test_contains_resident(&child));
        assert!(schedulers[0].has_task(&child));
        assert!(!schedulers[1].test_contains_resident(&child));
    }
}
