//! Isolation contract for process defaults shared by scheduler shards.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::{SpawnDefaults, SpawnOpts};
use dreamvm_sched::{Scheduler, SchedulerId};

#[test]
fn sibling_schedulers_share_spawn_defaults() {
    let primary = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut sibling = primary.new_sibling(SchedulerId(2));

    let primary_defaults = primary.spawn_defaults_store();
    let sibling_defaults = sibling.spawn_defaults_store();
    assert!(Arc::ptr_eq(&primary_defaults, &sibling_defaults));

    primary_defaults.with_mut(|defaults| defaults.min_heap_size = 777);
    let pid = sibling.process_table_mut().spawn(SpawnOpts::default());
    assert_eq!(
        sibling
            .process_table()
            .get(&pid)
            .unwrap()
            .flags
            .min_heap_size,
        777
    );
}

#[test]
fn concurrent_independent_vm_mutation_and_spawn_do_not_cross_contaminate() {
    let a = Scheduler::new(AtomTable::default(), BifTable::new());
    let b = Scheduler::new(AtomTable::default(), BifTable::new());
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let a_barrier = Arc::clone(&barrier);
    let a_thread = std::thread::spawn(move || {
        let mut scheduler = a;
        scheduler
            .spawn_defaults_store()
            .with_mut(|defaults| defaults.min_heap_size = 777);
        a_barrier.wait();
        let pid = scheduler.process_table_mut().spawn(SpawnOpts::default());
        scheduler
            .process_table()
            .get(&pid)
            .unwrap()
            .flags
            .min_heap_size
    });

    let b_thread = std::thread::spawn(move || {
        let mut scheduler = b;
        scheduler
            .spawn_defaults_store()
            .with_mut(|defaults| defaults.min_heap_size = 999);
        barrier.wait();
        let pid = scheduler.process_table_mut().spawn(SpawnOpts::default());
        scheduler
            .process_table()
            .get(&pid)
            .unwrap()
            .flags
            .min_heap_size
    });

    assert_eq!(a_thread.join().unwrap(), 777);
    assert_eq!(b_thread.join().unwrap(), 999);
}

#[test]
fn independent_schedulers_have_independent_spawn_defaults() {
    let mut a = Scheduler::new(AtomTable::default(), BifTable::new());
    let mut b = Scheduler::new(AtomTable::default(), BifTable::new());

    let a_defaults = a.spawn_defaults_store();
    let b_defaults = b.spawn_defaults_store();
    assert!(!Arc::ptr_eq(&a_defaults, &b_defaults));

    a_defaults.with_mut(|defaults| {
        defaults.min_heap_size = 777;
        defaults.fullsweep_after = 3;
        defaults.max_heap_size = 10_000;
        defaults.backtrace_depth = 2;
    });

    let a_pid = a.process_table_mut().spawn(SpawnOpts::default());
    let b_pid = b.process_table_mut().spawn(SpawnOpts::default());
    let a_process = a.process_table().get(&a_pid).unwrap();
    let b_process = b.process_table().get(&b_pid).unwrap();

    assert_eq!(a_process.flags.min_heap_size, 777);
    assert_eq!(a_process.flags.fullsweep_after, Some(3));
    assert_eq!(a_process.flags.max_heap_size, Some(10_000));
    assert_eq!(
        b_process.flags.min_heap_size,
        SpawnDefaults::default().min_heap_size
    );
    assert_eq!(b_process.flags.fullsweep_after, None);
    assert_eq!(b_process.flags.max_heap_size, None);
    assert_eq!(
        b_defaults.get().backtrace_depth,
        SpawnDefaults::default().backtrace_depth
    );
}
