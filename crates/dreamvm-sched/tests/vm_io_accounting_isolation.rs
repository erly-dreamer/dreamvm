//! Per-VM ownership for `statistics(io)` socket-wire totals.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_sched::Scheduler;

fn scheduler() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

#[test]
fn alternating_vm_io_updates_and_recreation_are_isolated() {
    let a = scheduler();
    let b = scheduler();
    let a_io = a.io_accounting();
    let b_io = b.io_accounting();
    assert!(!Arc::ptr_eq(&a_io, &b_io));

    a_io.record_output(11);
    b_io.record_input(23);
    a_io.record_input(7);
    b_io.record_output(5);
    assert_eq!(a_io.totals(), (7, 11));
    assert_eq!(b_io.totals(), (23, 5));

    drop(a);
    let recreated = scheduler();
    let recreated_io = recreated.io_accounting();
    assert!(!Arc::ptr_eq(&a_io, &recreated_io));
    assert_eq!(recreated_io.totals(), (0, 0));
}
