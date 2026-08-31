//! Process-BIF aggregation across crates (Audit round 2, B#2).
//!
//! The interpreter's process-aware BIF dispatch consults a single
//! [`ProcessBifTable`] (`Environment::bifs::process_bif_table`).
//! `ProcessBifTable::new` builds it from the shared
//! `dreamvm_process::ProcessBifRegistration` inventory. Every process-aware
//! BIF in every linked crate, collected at link time.
//!
//! `dreamvm-bif-ssl` is the one non-`dreamvm-bif-erlang` such crate:
//! `ssl:controlling_process/2` needs the caller pid to enforce TCP listener
//! ownership during a handover, so it is a process-aware BIF rather than only
//! a stateless `BifTable` entry. Because it submits against the
//! shared inventory, `ProcessBifTable::new` collects it automatically in any
//! binary that links the ssl crate, with no manual `extend_from` aggregation.
//! `dreamvm-bif-inet` and `dreamvm-bif-pg` have no process-aware BIFs.
//!
//! These tests drive the REAL production aggregation. They build a
//! `Scheduler` (which runs `Environment::new`, the production wiring) and assert
//! against the live `process_bif_table`. No mocks: a mock here would assert on
//! the mock, not the VM (CLAUDE.md test discipline).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_sched::Scheduler;

/// `erlang:self/0` -- a `dreamvm-bif-erlang` process BIF -- must still resolve
/// after the aggregation. Guards against the seed registry being dropped when
/// the foreign registries are folded in.
#[test]
fn erlang_self_still_resolves_after_aggregation() {
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    assert!(
        table.lookup("erlang", "self", 0).is_some(),
        "erlang:self/0 must resolve through the aggregated process-BIF table"
    );
}

/// `ssl:controlling_process/2` -- a `dreamvm-bif-ssl` process BIF -- must
/// resolve through the SAME aggregated table the interpreter consults. This is
/// the entry the aggregation enables: before B#2 it was absent from the
/// process-BIF table entirely.
#[test]
fn ssl_controlling_process_resolves_through_aggregated_table() {
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    let idx = table.lookup("ssl", "controlling_process", 2).expect(
        "ssl:controlling_process/2 must resolve through the aggregated process-BIF table; \
         the shared registration inventory must include every linked process-aware BIF",
    );

    // The slot carries the registry's declared cost -- proving it is the ssl
    // entry that landed at this index, not an erlang shadow.
    assert_eq!(
        table.cost(idx, &[]),
        Some(5),
        "ssl:controlling_process/2's slot must carry its registry cost (5)"
    );
}

/// In the default composition, direct `gen_tcp:controlling_process/2` is a
/// stateless `BifFn` in `dreamvm_bif_inet::BIF_REGISTRY`. The selected route is
/// a lexical scheduler transaction. Neither is a process-aware BIF, so neither
/// belongs in the process-BIF table.
#[test]
fn inet_controlling_process_is_not_in_the_process_bif_table() {
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    assert!(
        table.lookup("gen_tcp", "controlling_process", 2).is_none(),
        "the default direct gen_tcp:controlling_process/2 is a stateless BifFn and \
         the selected route is a lexical scheduler transaction; neither belongs \
         in the process-BIF table"
    );
}
