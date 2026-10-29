#![cfg(feature = "beam")]

//! Exact activated dispatch snapshot invariants.
//!
//! Portable modules enter callable-current and dispatch state through one
//! joined scheduler transaction. Every returned snapshot is the immutable
//! dispatch view installed by that transaction, so an older snapshot remains
//! stable while later generations publish.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_sched::Scheduler;

fn lower_fixture(name: &str) -> DreamModule {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|error| panic!("parse_beam({name}) failed: {error:?}"));
    lower(&repr, &BifTable::new()).unwrap_or_else(|error| panic!("lower({name}) failed: {error:?}"))
}

#[test]
fn dispatch_snapshot_stays_stable_across_joined_activation() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let before = scheduler
        .activate_portable_module_batch(Vec::new())
        .expect("empty batch returns the exact current snapshot");

    let factorial = Arc::new(lower_fixture("factorial"));
    let module_name = factorial.module_name().clone();
    let after = scheduler
        .activate_portable_module_batch(vec![factorial])
        .expect("fixture activation publishes callable and dispatch state");
    let module_index = scheduler
        .atom_table()
        .existing(module_name.as_str())
        .expect("activation interns the module atom");

    assert!(!before.contains_key(&module_index));
    assert!(after.contains_key(&module_index));
    assert!(Arc::ptr_eq(
        after.get(&module_index).expect("snapshot owner"),
        &scheduler
            .acquire_current_dispatch_module(&module_index)
            .expect("current dispatch owner"),
    ));
}

#[test]
fn snapshot_between_activations_keeps_only_its_exact_generation_set() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let factorial = Arc::new(lower_fixture("factorial"));
    let factorial_name = factorial.module_name().clone();
    let middle = scheduler
        .activate_portable_module_batch(vec![factorial])
        .expect("first activation publishes");
    let factorial_index = scheduler
        .atom_table()
        .existing(factorial_name.as_str())
        .expect("first module atom");

    let ring = Arc::new(lower_fixture("ring"));
    let ring_name = ring.module_name().clone();
    let final_snapshot = scheduler
        .activate_portable_module_batch(vec![ring])
        .expect("second activation publishes");
    let ring_index = scheduler
        .atom_table()
        .existing(ring_name.as_str())
        .expect("second module atom");

    assert!(middle.contains_key(&factorial_index));
    assert!(!middle.contains_key(&ring_index));
    assert!(final_snapshot.contains_key(&factorial_index));
    assert!(final_snapshot.contains_key(&ring_index));
}

#[test]
fn joined_activation_publishes_the_module_export_surface() {
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    scheduler
        .activate_portable_module(Arc::new(lower_fixture("factorial")))
        .expect("fixture activation publishes");

    assert_eq!(scheduler.export_status("factorial", "fact", 1), Some(true));
    assert_eq!(
        scheduler.export_status("factorial", "missing", 1),
        Some(false)
    );
}
