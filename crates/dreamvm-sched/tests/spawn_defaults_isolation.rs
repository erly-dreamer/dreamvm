#![cfg(feature = "beam")]

//! Isolation contract for process defaults shared by scheduler shards.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{SpawnDefaults, SpawnOpts};
use dreamvm_sched::{Scheduler, SchedulerId};

#[test]
fn sibling_schedulers_share_spawn_defaults() {
    let primary =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut sibling = primary.new_sibling(SchedulerId(2));

    let primary_defaults = primary.spawn_defaults_store();
    let sibling_defaults = sibling.spawn_defaults_store();
    assert!(Arc::ptr_eq(&primary_defaults, &sibling_defaults));

    primary_defaults.with_mut(|defaults| defaults.min_heap_size = 777);
    let pid = sibling.test_admit_resident(SpawnOpts::default());
    assert_eq!(
        sibling
            .test_with_resident(&pid, |process| process.flags.min_heap_size)
            .unwrap(),
        777
    );
}

#[test]
fn concurrent_independent_vm_mutation_and_spawn_do_not_cross_contaminate() {
    let a = Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let b = Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let a_barrier = Arc::clone(&barrier);
    let a_thread = std::thread::spawn(move || {
        let mut scheduler = a;
        scheduler
            .spawn_defaults_store()
            .with_mut(|defaults| defaults.min_heap_size = 777);
        a_barrier.wait();
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident(&pid, |process| process.flags.min_heap_size)
            .unwrap()
    });

    let b_thread = std::thread::spawn(move || {
        let mut scheduler = b;
        scheduler
            .spawn_defaults_store()
            .with_mut(|defaults| defaults.min_heap_size = 999);
        barrier.wait();
        let pid = scheduler.test_admit_resident(SpawnOpts::default());
        scheduler
            .test_with_resident(&pid, |process| process.flags.min_heap_size)
            .unwrap()
    });

    assert_eq!(a_thread.join().unwrap(), 777);
    assert_eq!(b_thread.join().unwrap(), 999);
}

#[test]
fn independent_schedulers_have_independent_spawn_defaults() {
    let mut a =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let mut b =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");

    let a_defaults = a.spawn_defaults_store();
    let b_defaults = b.spawn_defaults_store();
    assert!(!Arc::ptr_eq(&a_defaults, &b_defaults));

    a_defaults.with_mut(|defaults| {
        defaults.min_heap_size = 777;
        defaults.fullsweep_after = 3;
        defaults.max_heap_size = 10_000;
        defaults.backtrace_depth = 2;
    });

    let a_pid = a.test_admit_resident(SpawnOpts::default());
    let b_pid = b.test_admit_resident(SpawnOpts::default());
    let a_flags = a
        .test_with_resident(&a_pid, |process| {
            (
                process.flags.min_heap_size,
                process.flags.fullsweep_after,
                process.flags.max_heap_size,
            )
        })
        .unwrap();
    let b_flags = b
        .test_with_resident(&b_pid, |process| {
            (
                process.flags.min_heap_size,
                process.flags.fullsweep_after,
                process.flags.max_heap_size,
            )
        })
        .unwrap();

    assert_eq!(a_flags.0, 777);
    assert_eq!(a_flags.1, Some(3));
    assert_eq!(a_flags.2, Some(10_000));
    assert_eq!(b_flags.0, SpawnDefaults::default().min_heap_size);
    assert_eq!(b_flags.1, None);
    assert_eq!(b_flags.2, None);
    assert_eq!(
        b_defaults.get().backtrace_depth,
        SpawnDefaults::default().backtrace_depth
    );
}
