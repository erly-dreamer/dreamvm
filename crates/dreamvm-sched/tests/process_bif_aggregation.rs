//! Process-BIF aggregation across crates (Audit round 2, B#2).
//!
//! The interpreter's process-aware BIF dispatch consults a single
//! [`ProcessBifTable`] (`Environment::bifs::process_bif_table`). That table is
//! seeded from `dreamvm_bif_erlang::PROCESS_BIF_REGISTRY` (the `erlang:*`
//! surface) and -- as of this change -- extended at VM startup
//! (`Environment::new`) with other crates' process-aware registries.
//!
//! `dreamvm-bif-ssl` is the one such crate: `ssl:controlling_process/2` needs
//! `&mut ProcessTable` to flush the old owner's mailbox during the ownership
//! handover, so it lives in `ssl::PROCESS_BIF_REGISTRY` rather than the
//! stateless `BifTable`. Before the aggregation it was unreachable through the
//! process-BIF dispatch path (the owner-gated mailbox-flush half).
//! `dreamvm-bif-inet` and `dreamvm-bif-pg` have no process-aware BIFs, so there
//! is nothing to aggregate from them.
//!
//! These tests drive the REAL production aggregation -- they build a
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
         dreamvm_bif_ssl::PROCESS_BIF_REGISTRY is folded into ProcessBifTable at \
         Environment::new (Audit round 2, B#2)",
    );

    // The slot carries the registry's declared cost -- proving it is the ssl
    // entry that landed at this index, not an erlang shadow.
    assert_eq!(
        table.cost(idx),
        Some(5),
        "ssl:controlling_process/2's slot must carry its registry cost (5)"
    );
}

/// `gen_tcp:controlling_process/2` is a STATELESS `BifFn` in
/// `dreamvm_bif_inet::BIF_REGISTRY`, not a process-aware BIF -- inet exposes no
/// `PROCESS_BIF_REGISTRY`. It must therefore NOT appear in the process-BIF
/// table; the aggregation only pulls genuine process-aware registries.
#[test]
fn inet_controlling_process_is_not_in_the_process_bif_table() {
    let sched = Scheduler::new(AtomTable::default(), BifTable::new());
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    assert!(
        table.lookup("gen_tcp", "controlling_process", 2).is_none(),
        "gen_tcp:controlling_process/2 is a stateless BifFn (dreamvm-bif-inet has no \
         process-aware registry) and must not leak into the process-BIF table"
    );
}
