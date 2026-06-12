//! Chunk 5 snapshot-discipline test: `ModuleRegistry` reader-snapshot invariant.
//!
//! `docs/design/scheduler-environment-decomposition.md` Chunk 5 codifies the
//! OTP code-index reader-snapshot contract in `Environment::modules`:
//!
//!   A dispatch-table snapshot taken before a `register_module` call sees the
//!   OLD table consistently -- the new module is not visible to a snapshot that
//!   was cloned before the write lock was acquired.
//!
//! This test verifies that invariant directly without scheduling any BEAM
//! processes: it clones a dispatch snapshot, registers a new module via
//! `Scheduler::register_module`, then confirms:
//!   1. The pre-register snapshot is unchanged (old view).
//!   2. A fresh `module_table()` snapshot sees the new module (new view).
//!
//! Single-threaded because `Scheduler` is PS (per-scheduler, not `Sync`).
//! The invariant under test is purely structural: that `Arc::clone` of the
//! dispatch table is atomic and that a swap inside `ModuleRegistry` leaves
//! previously-cloned Arcs pointing to the immutable old map.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_sched::Scheduler;
use dreamvm_term::AtomIndex;

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

fn lower_fixture(name: &str, sched: &Scheduler) -> Arc<DreamModule> {
    let bytes = dreamvm_test_fixtures::fixture_bytes(name);
    let repr = dreamvm_loader::parse_beam(bytes)
        .unwrap_or_else(|e| panic!("parse_beam({name}) failed: {e:?}"));
    let dm = lower(&repr, &TableLowerer(sched.atom_table()), &BifTable::new())
        .unwrap_or_else(|e| panic!("lower({name}) failed: {e:?}"));
    Arc::new(dm)
}

/// Snapshot taken before `register_module` must not see the newly registered
/// module (the old view is stable); a snapshot taken after must see it.
#[test]
fn dispatch_snapshot_stable_across_register() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    // Phase 1: snapshot the initial (empty) dispatch table.
    // After Scheduler::new the table has no user modules.
    let snapshot_before = sched.module_table();

    // Phase 2: register the factorial fixture.
    let dm = lower_fixture("factorial", &sched);
    let module_name_idx = dm.name.clone();
    sched.register_module(Arc::clone(&dm));

    // Phase 3: the pre-register snapshot must NOT see the new module.
    assert!(
        !snapshot_before.contains_key(&module_name_idx),
        "snapshot taken BEFORE register_module must not contain the new module \
         (Arc-swap must leave pre-existing clones pointing to the old HashMap)"
    );

    // Phase 4: a fresh snapshot taken after the register MUST see the new module.
    let snapshot_after = sched.module_table();
    assert!(
        snapshot_after.contains_key(&module_name_idx),
        "fresh snapshot taken AFTER register_module must contain the newly registered module"
    );
}

/// Registering a second module leaves a snapshot taken between the two
/// registrations consistent: it sees the first module but not the second.
#[test]
fn dispatch_snapshot_consistent_between_consecutive_registers() {
    let mut sched = Scheduler::new(AtomTable::default(), BifTable::new());

    // Register the first module.
    let dm1 = lower_fixture("factorial", &sched);
    let name1 = dm1.name.clone();
    sched.register_module(Arc::clone(&dm1));

    // Snapshot taken after first register, before second.
    let snapshot_mid = sched.module_table();

    // Register the second module.
    let dm2 = lower_fixture("ring", &sched);
    let name2 = dm2.name.clone();
    sched.register_module(Arc::clone(&dm2));

    // The mid-snapshot sees the first module but not the second.
    assert!(
        snapshot_mid.contains_key(&name1),
        "mid-snapshot must contain the first registered module"
    );
    assert!(
        !snapshot_mid.contains_key(&name2),
        "mid-snapshot must NOT contain the second module (registered after snapshot)"
    );

    // A fresh snapshot sees both modules.
    let snapshot_final = sched.module_table();
    assert!(
        snapshot_final.contains_key(&name1),
        "final snapshot must contain module 1"
    );
    assert!(
        snapshot_final.contains_key(&name2),
        "final snapshot must contain module 2"
    );
}
