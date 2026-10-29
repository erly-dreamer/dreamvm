#![cfg(feature = "beam")]

//! Per-VM ownership of live TCP listener and socket tables.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{Scheduler, SchedulerId};

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

#[test]
fn independent_vms_own_tcp_registries_despite_colliding_nonode_pids() {
    let mut a = scheduler();
    let mut b = scheduler();
    let a_registry = a.tcp_registry();
    let b_registry = b.tcp_registry();

    assert!(!Arc::ptr_eq(&a_registry, &b_registry));
    let pid_a = a.test_admit_resident(SpawnOpts::default());
    let pid_b = b.test_admit_resident(SpawnOpts::default());
    assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");

    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a_registry, &sibling.tcp_registry()));
    drop(sibling);

    drop(a);
    let recreated_a = scheduler();
    assert!(!Arc::ptr_eq(&a_registry, &recreated_a.tcp_registry()));
    assert!(!Arc::ptr_eq(&b_registry, &recreated_a.tcp_registry()));
}

#[test]
fn independent_vms_own_disjoint_classic_socket_monitor_registries() {
    let a = scheduler();
    let b = scheduler();
    let a_registry = a.inet_monitor_registry();
    let b_registry = b.inet_monitor_registry();

    assert!(!Arc::ptr_eq(&a_registry, &b_registry));

    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a_registry, &sibling.inet_monitor_registry()));

    drop(sibling);
    drop(a);
    let recreated_a = scheduler();
    assert!(!Arc::ptr_eq(
        &a_registry,
        &recreated_a.inet_monitor_registry()
    ));
    assert!(!Arc::ptr_eq(
        &b_registry,
        &recreated_a.inet_monitor_registry()
    ));
}
