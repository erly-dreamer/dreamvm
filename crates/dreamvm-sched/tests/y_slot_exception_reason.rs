#![cfg(feature = "beam")]

//! A Y-sourced `badmatch` builds its reason from the active frame, not from
//! stale storage above the frame top.
//!
//! OTP builds `{badmatch, bad}` for `y_slot_exception_reason:after_caught_deep/0`
//! (probed on the pinned OTP).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::Scheduler;
use erly_etf::Term;

fn run(function: &str) -> Term {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "y_slot_exception_reason",
    ))
    .expect("parse fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), BifTable::new()).expect("qualified test VM clock");
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("fixture activation");
    let function = scheduler.atom_table().intern(function).expect("function");
    let entry = scheduler
        .prepare_selected_direct_entry(function, &[])
        .expect("entry");
    let pid = scheduler.spawn_activated_module(owner, entry, SpawnOpts::default());
    let result = scheduler
        .run_entry(&pid)
        .expect("workload catches its own error");
    owned_to_etf(result).expect("portable result")
}

fn reason(tag: &str) -> Term {
    let atom = |name: &str| Term::Atom(erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap());
    Term::Tuple(vec![atom(tag), atom("bad")])
}

#[test]
fn badmatch_after_a_caught_deeper_frame_reads_the_active_frame() {
    assert_eq!(run("after_caught_deep"), reason("badmatch"));
}
