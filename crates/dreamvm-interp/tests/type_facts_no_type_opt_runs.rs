//! Type-chunk plumbing Step 1, execution half of the pure-overlay proof.
//!
//! `dreamvm-ir`'s `type_facts_empty_for_no_type_opt_build` test proves the
//! `+no_type_opt` factorial fixture lowers with an EMPTY operand-type-fact side
//! table. This test closes the loop from the other side: the same fixture, run
//! through the full VM, computes the correct factorial values. Together they
//! establish that the fact table is a pure overlay -- a module with no facts
//! lowers AND runs correctly, so the facts can never be a correctness
//! dependency.
//!
//! `dreamvm-ir` cannot execute bytecode (the interpreter depends on it, so a
//! dev-dep back would be a cycle), which is why the execution assertion lives
//! here in a crate that can reach `Vm`.
//!
//! OTP 29.0.5 oracle (verified live against the committed fixture):
//!   factorial_no_type_opt:fact(0)  -> 1
//!   factorial_no_type_opt:fact(5)  -> 120
//!   factorial_no_type_opt:fact(10) -> 3628800

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::*;

use dreamvm::Vm;
use erly_etf::Term;

fn fact(n: i64) -> Term {
    let mut vm = Vm::new();
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes(
        "factorial_no_type_opt",
    ))
    .expect("factorial_no_type_opt.beam must load");
    vm.run_scheduled_etf("factorial_no_type_opt", "fact", &[integer(n)])
        .map(portable)
        .unwrap_or_else(|e| panic!("fact({n}) raised: {e:?}"))
}

#[test]
fn no_type_opt_factorial_runs_correctly() {
    assert_eq!(fact(0), integer(1i64));
    assert_eq!(fact(5), integer(120i64));
    assert_eq!(fact(10), integer(3_628_800i64));
}
