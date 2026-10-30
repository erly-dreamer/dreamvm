//! Cross-scheduler proofs for joined resident and root-host admission.

#![cfg(feature = "beam")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{
    ExitReason, PendingMessageTracker, PendingWorkLimit, PendingWorkLimits, RegName, SpawnOpts,
};
use dreamvm_rust_process::RustProcess;
use dreamvm_sched::{
    RootRustHostAdmissionError, RootRustHostConfig, Scheduler, SchedulerSet, home_index,
};
use dreamvm_term::OwnedTerm;

struct RootProbe {
    tracker: PendingMessageTracker,
    drops: Arc<AtomicUsize>,
}

impl Drop for RootProbe {
    fn drop(&mut self) {
        self.drops.fetch_add(1, Ordering::SeqCst);
    }
}

impl RustProcess for RootProbe {
    fn pending_message_tracker(&self) -> Option<PendingMessageTracker> {
        Some(self.tracker.clone())
    }

    fn handle_message_owned(&mut self, _msg: OwnedTerm) {}
}

fn terminate_and_drive(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    scheduler.terminate_process(pid, ExitReason::Kill);
    for _ in 0..10_000 {
        if !scheduler.test_contains_resident(pid) {
            return;
        }
        let _ = scheduler.run_one();
    }
    panic!("root host physical retirement did not finish within bounded slots");
}

#[test]
fn sibling_root_host_publishes_and_retires_its_exact_static_home() {
    const N: usize = 2;

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let domain = primary.vm_identity_domain().clone();
    let mut schedulers = SchedulerSet::build(primary, N).into_schedulers();
    let mut owner = schedulers.remove(1);
    let sibling = schedulers.remove(0);
    let placement = owner.migration_override();
    let drops = Arc::new(AtomicUsize::new(0));
    let mut admitted = Vec::new();

    let routed = loop {
        let pid = owner
            .admit_root_rust_host(
                RootProbe {
                    tracker: PendingMessageTracker::new(),
                    drops: Arc::clone(&drops),
                },
                RootRustHostConfig::new(SpawnOpts::default(), "placed_root"),
            )
            .expect("root host admission");
        if home_index(&pid, &domain, N) != Some(1) {
            break pid;
        }
        admitted.push(pid);
        assert!(
            admitted.len() < 64,
            "the test PID stream must exercise a non-default scheduler home"
        );
    };

    assert_eq!(placement.get(&routed), Some(1));
    assert!(owner.test_contains_resident(&routed));
    assert!(!sibling.test_contains_resident(&routed));

    terminate_and_drive(&mut owner, &routed);
    assert_eq!(placement.get(&routed), None);
    for pid in admitted {
        terminate_and_drive(&mut owner, &pid);
    }
}

#[test]
fn sibling_root_name_race_keeps_one_exact_live_host() {
    struct AdmissionReport {
        index: usize,
        baseline: usize,
        admitted: Option<dreamvm_term::Pid>,
        existing: Option<dreamvm_term::Pid>,
    }

    struct OwnerReport {
        index: usize,
        registered: Option<RegName>,
        resident_count: usize,
        contains_winner: bool,
        winner_has_limits: Option<bool>,
        registered_after_close: Option<RegName>,
        resident_count_after_close: usize,
        contains_winner_after_close: bool,
        placement_after_close: Option<usize>,
    }

    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let name = primary
        .atom_table()
        .intern("sibling_root_race")
        .expect("atom capacity");
    let schedulers = SchedulerSet::build(primary, 2).into_schedulers();
    let barrier = Arc::new(Barrier::new(2));
    let inspect_barrier = Arc::new(Barrier::new(2));
    let cleanup_barrier = Arc::new(Barrier::new(2));
    let limits = PendingWorkLimits::new()
        .with_pending_messages(PendingWorkLimit::new(1).expect("positive pending-message limit"));
    let drops = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];
    let (admission_tx, admission_rx) = std::sync::mpsc::channel();
    let mut winner_senders = Vec::new();

    let handles: Vec<_> = schedulers
        .into_iter()
        .zip(drops.iter())
        .enumerate()
        .map(|(index, (mut scheduler, drops))| {
            let barrier = Arc::clone(&barrier);
            let inspect_barrier = Arc::clone(&inspect_barrier);
            let cleanup_barrier = Arc::clone(&cleanup_barrier);
            let drops = Arc::clone(drops);
            let name = name.clone();
            let admission_tx = admission_tx.clone();
            let (winner_tx, winner_rx) = std::sync::mpsc::channel();
            winner_senders.push(winner_tx);
            std::thread::spawn(move || {
                let baseline = scheduler.test_resident_count();
                barrier.wait();
                let result = scheduler.admit_root_rust_host(
                    RootProbe {
                        tracker: PendingMessageTracker::new(),
                        drops,
                    },
                    RootRustHostConfig::new(
                        SpawnOpts {
                            pending_work_limits: limits,
                            ..SpawnOpts::default()
                        },
                        "sibling_root",
                    )
                    .registered(name.clone()),
                );
                let (admitted, existing) = match result {
                    Ok(pid) => (Some(pid), None),
                    Err(RootRustHostAdmissionError::Name {
                        existing: Some(RegName::Pid(pid)),
                        ..
                    }) => (None, Some(pid)),
                    Err(error) => panic!("unexpected root admission result: {error}"),
                };
                let owns_winner = admitted.is_some();
                admission_tx
                    .send(AdmissionReport {
                        index,
                        baseline,
                        admitted: admitted.clone(),
                        existing: existing.clone(),
                    })
                    .expect("the coordinator awaits both admission results");
                drop(admission_tx);
                let winner = winner_rx
                    .recv()
                    .expect("the coordinator publishes the winning PID");
                let registered = scheduler.process_services().whereis_name(&name);
                let resident_count = scheduler.test_resident_count();
                let contains_winner = scheduler.test_contains_resident(&winner);
                let winner_has_limits = scheduler.test_with_resident(&winner, |process| {
                    !process.pending_work_limits().is_empty()
                });
                inspect_barrier.wait();
                if owns_winner {
                    terminate_and_drive(&mut scheduler, &winner);
                }
                cleanup_barrier.wait();
                let report = OwnerReport {
                    index,
                    registered,
                    resident_count,
                    contains_winner,
                    winner_has_limits,
                    registered_after_close: scheduler.process_services().whereis_name(&name),
                    resident_count_after_close: scheduler.test_resident_count(),
                    contains_winner_after_close: scheduler.test_contains_resident(&winner),
                    placement_after_close: scheduler.migration_override().get(&winner),
                };
                drop(scheduler);
                report
            })
        })
        .collect();
    drop(admission_tx);
    let admissions: Vec<_> = (0..2)
        .map(|_| {
            admission_rx
                .recv()
                .expect("each owner reports one admission result")
        })
        .collect();

    let winner = admissions
        .iter()
        .find_map(|report| report.admitted.clone())
        .expect("one root admission wins");
    assert_eq!(
        admissions
            .iter()
            .filter(|report| report.admitted.is_some())
            .count(),
        1
    );
    assert_eq!(
        admissions
            .iter()
            .filter(|report| report.existing.as_ref() == Some(&winner))
            .count(),
        1,
        "the loser reports the exact active sibling holder"
    );
    assert_eq!(
        drops
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .sum::<usize>(),
        1,
        "only the rejected host is dropped before scheduler teardown"
    );
    for sender in winner_senders {
        sender
            .send(winner.clone())
            .expect("each owner waits for the winning PID");
    }
    let owner_reports: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("root admission thread"))
        .collect();

    for report in &owner_reports {
        assert_eq!(report.registered, Some(RegName::Pid(winner.clone())));
        let admission = admissions
            .iter()
            .find(|admission| admission.index == report.index)
            .expect("each owner has one admission result");
        if admission.admitted.is_some() {
            assert_eq!(report.resident_count, admission.baseline + 1);
            assert!(report.contains_winner);
            assert_eq!(report.winner_has_limits, Some(true));
        } else {
            assert_eq!(report.resident_count, admission.baseline);
            assert!(!report.contains_winner);
            assert_eq!(report.winner_has_limits, None);
        }
        assert_eq!(report.registered_after_close, None);
        assert_eq!(report.resident_count_after_close, admission.baseline);
        assert!(!report.contains_winner_after_close);
        assert_eq!(report.placement_after_close, None);
    }
    assert_eq!(
        drops
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .sum::<usize>(),
        2,
        "the rejected and admitted hosts each drop exactly once"
    );
}

#[test]
fn rust_host_limits_follow_sibling_updates_and_local_constraint() {
    let mut owner =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let sibling = owner.new_sibling(dreamvm_sched::SchedulerId(2));
    let drops = Arc::new(AtomicUsize::new(0));
    let admit = |owner: &mut Scheduler, limits| {
        owner
            .admit_root_rust_host(
                RootProbe {
                    tracker: PendingMessageTracker::new(),
                    drops: Arc::clone(&drops),
                },
                RootRustHostConfig::new(
                    SpawnOpts {
                        pending_work_limits: limits,
                        ..SpawnOpts::default()
                    },
                    "policy_probe",
                ),
            )
            .expect("root host admission")
    };
    let sender = owner.vm_identity_domain().mint_pid(1000, 0).unwrap();
    sibling.set_max_signal_queue_len(2).unwrap();
    let host = admit(&mut owner, PendingWorkLimits::new());
    owner
        .test_with_resident_mut_preserving_membership(&host, |_| ())
        .expect("claim the host's resident home");
    owner.drive_rust_hosts_for_bench();
    sibling.set_max_signal_queue_len(0).unwrap();
    owner
        .test_with_resident_mut_preserving_membership(&host, |process| {
            process.push_signal(dreamvm_process::Signal::link(sender.clone()));
        })
        .expect("host remains resident");
    owner.drive_rust_hosts_for_bench();
    assert!(owner.is_alive(&host), "relaxed defaults preserve the host");

    sibling.set_max_signal_queue_len(1).unwrap();
    owner
        .test_with_resident_mut_preserving_membership(&host, |process| {
            process.push_signal(dreamvm_process::Signal::link(sender.clone()));
        })
        .expect("host remains resident");
    owner.drive_rust_hosts_for_bench();
    assert!(
        !owner.is_alive(&host),
        "sibling tightening terminates the host"
    );

    sibling.set_max_signal_queue_len(0).unwrap();
    let local = admit(
        &mut owner,
        PendingWorkLimits::new().with_pending_signals(PendingWorkLimit::new(1).unwrap()),
    );
    owner
        .test_with_resident_mut_preserving_membership(&local, |process| {
            process.push_signal(dreamvm_process::Signal::link(sender));
        })
        .expect("host remains resident");
    owner.drive_rust_hosts_for_bench();
    assert!(!owner.is_alive(&local), "host-local limit remains in force");
}
