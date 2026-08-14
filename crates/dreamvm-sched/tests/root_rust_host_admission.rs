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
use dreamvm_term::Term;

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

    fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
        Vec::new()
    }
}

#[test]
fn sibling_root_host_publishes_and_retires_its_exact_static_home() {
    const N: usize = 2;

    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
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
    assert_eq!(owner.process_table().resolve_home(&routed), Some(1));
    assert_eq!(sibling.process_table().resolve_home(&routed), Some(1));
    assert!(owner.process_table().contains(&routed));
    assert!(!sibling.process_table().contains(&routed));

    owner.terminate_process(&routed, ExitReason::Kill);
    assert_eq!(placement.get(&routed), None);
    for pid in admitted {
        owner.terminate_process(&pid, ExitReason::Kill);
    }
}

#[test]
fn sibling_root_name_race_keeps_one_exact_live_host() {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let name = primary
        .atom_table()
        .intern("sibling_root_race")
        .expect("atom capacity");
    let schedulers = SchedulerSet::build(primary, 2).into_schedulers();
    let barrier = Arc::new(Barrier::new(2));
    let limits = PendingWorkLimits::new()
        .with_pending_messages(PendingWorkLimit::new(1).expect("positive pending-message limit"));
    let drops = [Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0))];

    let handles: Vec<_> = schedulers
        .into_iter()
        .zip(drops.iter())
        .map(|(mut scheduler, drops)| {
            let barrier = Arc::clone(&barrier);
            let drops = Arc::clone(drops);
            let name = name.clone();
            std::thread::spawn(move || {
                let baseline = scheduler.process_table().len();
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
                    .registered(name),
                );
                (scheduler, baseline, result)
            })
        })
        .collect();
    let mut outcomes: Vec<_> = handles
        .into_iter()
        .map(|handle| handle.join().expect("root admission thread"))
        .collect();

    let winner = outcomes
        .iter()
        .find_map(|(_, _, result)| result.as_ref().ok().cloned())
        .expect("one root admission wins");
    assert_eq!(
        outcomes
            .iter()
            .filter(|(_, _, result)| result.is_ok())
            .count(),
        1
    );
    assert_eq!(
        outcomes
            .iter()
            .filter(|(_, _, result)| matches!(
                result,
                Err(RootRustHostAdmissionError::Name {
                    existing: Some(RegName::Pid(pid)),
                    ..
                }) if pid == &winner
            ))
            .count(),
        1,
        "the loser reports the exact active sibling holder"
    );

    for (scheduler, baseline, result) in &outcomes {
        assert_eq!(
            scheduler.process_services().whereis_name(&name),
            Some(RegName::Pid(winner.clone()))
        );
        if result.is_ok() {
            assert_eq!(scheduler.process_table().len(), baseline + 1);
            assert!(scheduler.process_table().contains(&winner));
            assert!(
                scheduler
                    .process_table()
                    .has_pending_work_limited_processes()
            );
        } else {
            assert_eq!(scheduler.process_table().len(), *baseline);
            assert!(
                !scheduler
                    .process_table()
                    .has_pending_work_limited_processes()
            );
        }
    }
    assert_eq!(
        drops
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .sum::<usize>(),
        1,
        "only the rejected host is dropped before scheduler teardown"
    );

    outcomes.clear();
    assert_eq!(
        drops
            .iter()
            .map(|count| count.load(Ordering::SeqCst))
            .sum::<usize>(),
        2,
        "scheduler teardown drops the sole admitted host exactly once"
    );
}
