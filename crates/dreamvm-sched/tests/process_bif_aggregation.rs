#![cfg(feature = "beam")]

//! Process-BIF aggregation across crates (Audit round 2, B#2).
//!
//! The interpreter's process-aware BIF dispatch consults a single
//! [`ProcessBifTable`] (`Environment::bifs::process_bif_table`).
//! `ProcessBifTable::new` builds it from the shared
//! `dreamvm_process::ProcessBifRegistration` inventory. Every process-aware
//! BIF in every linked crate, collected at link time.
//!
//! OTP's `ssl.beam` owns its TLS processes over the selected inet substrate;
//! it contributes no native process BIF. `dreamvm-bif-inet` and
//! `dreamvm-bif-pg` have no process-aware BIFs.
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
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    assert!(
        table.lookup("erlang", "self", 0).is_some(),
        "erlang:self/0 must resolve through the aggregated process-BIF table"
    );
}

/// In the default composition, direct `gen_tcp:controlling_process/2` is a
/// stateless `BifFn` in `dreamvm_bif_inet::BIF_REGISTRY`. The selected route is
/// a lexical scheduler transaction. Neither is a process-aware BIF, so neither
/// belongs in the process-BIF table.
#[test]
fn inet_controlling_process_is_not_in_the_process_bif_table() {
    let sched =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let env = sched.arc_environment();
    let table = &env.bifs.process_bif_table;

    assert!(
        table.lookup("gen_tcp", "controlling_process", 2).is_none(),
        "the default direct gen_tcp:controlling_process/2 is a stateless BifFn and \
         the selected route is a lexical scheduler transaction; neither belongs \
         in the process-BIF table"
    );
}
