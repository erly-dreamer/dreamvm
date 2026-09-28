//! Per-VM ownership of TLS resources and session state.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{Scheduler, SchedulerId};

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

#[test]
fn independent_vms_own_tls_registries_with_colliding_nonode_pids() {
    let mut a = scheduler();
    let mut b = scheduler();
    let a_registry = a.tls_registry();
    let b_registry = b.tls_registry();

    assert!(!Arc::ptr_eq(&a_registry, &b_registry));
    let pid_a = a.test_admit_resident(SpawnOpts::default());
    let pid_b = b.test_admit_resident(SpawnOpts::default());
    assert_eq!(pid_a, pid_b, "independent nonode pid spaces overlap");

    let sibling = a.new_sibling(SchedulerId(2));
    assert!(Arc::ptr_eq(&a_registry, &sibling.tls_registry()));
    drop(sibling);

    drop(a);
    let recreated_a = scheduler();
    assert!(!Arc::ptr_eq(&a_registry, &recreated_a.tls_registry()));
    assert!(!Arc::ptr_eq(&b_registry, &recreated_a.tls_registry()));
}
