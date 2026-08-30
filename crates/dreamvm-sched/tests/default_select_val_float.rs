//! Real-bytecode proof for default `select_val` over boxed float literals.
//!
//! OTP 29.0.5 compiles `float_arith:select_float/1` to one `select_val`
//! instruction whose table contains `1.5` and `2.5`. The default interpreter
//! must compare those literals through the exact activated execution owner;
//! the small-integer index is only an optimization and cannot reject the
//! linear boxed-literal path.

#![cfg(not(feature = "term-heap-kernel-migration"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, Scheduler};
use dreamvm_term::{ReprView, Term};

#[test]
fn real_float_select_val_matches_the_pinned_otp_table() {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("float_arith"))
        .expect("parse float_arith fixture");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower float_arith fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), BifTable::new());
    let owner = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("fixture activation publishes one exact dispatch owner");
    let function = scheduler
        .atom_table()
        .intern("select_float")
        .expect("intern select_float/1");

    for (input, expected) in [
        (1.5, "one_point_five"),
        (2.5, "two_point_five"),
        (3.5, "other"),
    ] {
        let pid = scheduler.spawn_activated_module(
            Arc::clone(&owner),
            EntryPoint {
                function: function.clone(),
                args: vec![Term::from(input)],
            },
            SpawnOpts::default(),
        );
        let result = scheduler
            .run_entry(&pid)
            .unwrap_or_else(|error| panic!("select_float({input}) must run: {error:?}"));
        assert!(
            matches!(result.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected),
            "select_float({input}) must return {expected}, got {result:?}"
        );
    }
}
