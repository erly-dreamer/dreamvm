#![cfg(feature = "beam")]

//! Per-VM ownership of modern `socket` resources.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{Scheduler, SchedulerId};

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock")
}

#[test]
fn independent_vms_own_prim_socket_registries_with_colliding_nonode_pids() {
    let mut a = scheduler();
    let mut b = scheduler();
    let a_registry = a.prim_socket_registry();
    let b_registry = b.prim_socket_registry();

    assert!(!Arc::ptr_eq(&a_registry, &b_registry));
    let pid_a = a.test_admit_resident(SpawnOpts::default());
    let pid_b = b.test_admit_resident(SpawnOpts::default());
    assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");

    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a_registry, &sibling.prim_socket_registry()));
    drop(sibling);

    drop(a);
    let recreated_a = scheduler();
    assert!(!Arc::ptr_eq(
        &a_registry,
        &recreated_a.prim_socket_registry()
    ));
    assert!(!Arc::ptr_eq(
        &b_registry,
        &recreated_a.prim_socket_registry()
    ));
}
