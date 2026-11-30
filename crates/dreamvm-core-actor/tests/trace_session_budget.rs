//! Integration tests for Wave G3 backpressure-safe trace session queue budgets
//! (`#{budget => {max_queue, N}}`) and monotonic positive `weak_id`s.

#![allow(missing_docs)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, Barrier};

use dreamvm_core_actor::trace_registry::{
    DestroyOutcome, SessionTracer, TraceRegistry, TraceSessionBudget,
};
use dreamvm_core_word::RawWord;

#[test]
fn weak_ids_start_at_one_and_never_reuse_destroyed_ids() {
    let mut reg = TraceRegistry::default();
    let s1 = reg.create_session(1, 100, SessionTracer::Local(RawWord::small(1)));
    let s2 =
        reg.create_session_with_budget(1, 101, SessionTracer::Local(RawWord::small(2)), Some(64));
    assert_eq!(s1, 1);
    assert_eq!(s2, 2);

    assert!(matches!(
        reg.destroy_session(Some(100), 1, s1),
        DestroyOutcome::Destroyed(_)
    ));
    assert!(matches!(
        reg.destroy_session(Some(100), 1, s1),
        DestroyOutcome::AlreadyDestroyed
    ));

    let s3 = reg.create_session(1, 102, SessionTracer::None);
    assert_eq!(s3, 3);

    // Destroyed dynamic session must reject event admission immediately.
    assert!(!reg.try_admit_session_event(Some(s1), 0));
    // Legacy `None` session stays unbounded.
    assert!(reg.try_admit_session_event(None, 1_000_000));
}

#[test]
fn session_budget_enforces_max_queue_updates_dynamically_and_counts_drops_atomically() {
    let mut reg = TraceRegistry::default();
    let unbounded = reg.create_session(2, 200, SessionTracer::Local(RawWord::small(10)));
    assert_eq!(reg.session_budget(unbounded), Some((None, 0)));
    assert!(reg.try_admit_session_event(Some(unbounded), 50_000));

    let bounded =
        reg.create_session_with_budget(2, 201, SessionTracer::Local(RawWord::small(11)), Some(4));
    assert_eq!(reg.session_budget(bounded), Some((Some(4), 0)));

    // Queue lengths 0..4 are admitted; >= 4 overflow and increment dropped_events.
    for qlen in 0..4 {
        assert!(reg.try_admit_session_event(Some(bounded), qlen));
    }
    assert!(!reg.try_admit_session_event(Some(bounded), 4));
    assert!(!reg.try_admit_session_event(Some(bounded), 10));
    assert_eq!(reg.session_budget(bounded), Some((Some(4), 2)));

    // Dynamic budget update via set_session_budget.
    assert!(reg.set_session_budget(bounded, Some(12)));
    assert!(reg.try_admit_session_event(Some(bounded), 10));
    assert!(!reg.try_admit_session_event(Some(bounded), 12));
    assert_eq!(reg.session_budget(bounded), Some((Some(12), 3)));

    // Contended multi-threaded drop accounting using the lock-free handle.
    let (cap, counter) = reg.session_budget_handle(bounded).expect("budget handle");
    assert_eq!(cap, Some(12));
    let budget_snapshot = TraceSessionBudget {
        max_queue: cap,
        dropped_events: counter.clone(),
    };
    let barrier = Arc::new(Barrier::new(4));
    std::thread::scope(|s| {
        for _ in 0..4 {
            let b = Arc::clone(&barrier);
            let snap = budget_snapshot.clone();
            s.spawn(move || {
                b.wait();
                for _ in 0..250 {
                    assert!(!snap.try_admit(12));
                }
            });
        }
    });
    assert_eq!(counter.load(Ordering::Relaxed), 1_003);
    assert_eq!(reg.session_budget(bounded), Some((Some(12), 1_003)));

    // Zero clamps to 1, and unknown session updates return false.
    assert!(reg.set_session_budget(bounded, Some(0)));
    assert_eq!(reg.session_budget(bounded), Some((Some(1), 1_003)));
    assert!(!reg.set_session_budget(999_999, Some(5)));
    assert_eq!(reg.session_budget(999_999), None);
}
