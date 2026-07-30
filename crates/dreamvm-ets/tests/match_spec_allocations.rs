//! Allocation regression for compiled match-spec bindings.

use std::alloc::System;
use std::hint::black_box;

use dreamvm_ets::{compile_match_spec, vec_to_list};
use dreamvm_term::Term;
use stats_alloc::{INSTRUMENTED_SYSTEM, Region, StatsAlloc};

#[global_allocator]
static GLOBAL: &StatsAlloc<System> = &INSTRUMENTED_SYSTEM;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("test atom"))
}

fn list(items: Vec<Term>) -> Term {
    vec_to_list(items)
}

fn tuple(items: Vec<Term>) -> Term {
    Term::tuple(items)
}

fn compiled_spec() -> dreamvm_ets::MatchSpec {
    let clause = tuple(vec![
        tuple(vec![atom("$1"), atom("$2")]),
        list(Vec::new()),
        list(vec![atom("$2")]),
    ]);
    compile_match_spec(&list(vec![clause])).expect("compile match spec")
}

#[test]
fn warmed_match_spec_runs_reuse_binding_storage() {
    assert_recycled_bindings_are_reset_between_clauses();

    let spec = compiled_spec();
    let object = tuple(vec![Term::int(7), Term::int(11)]);

    assert_eq!(spec.run(&object), Some(Term::int(11)));

    let region = Region::new(GLOBAL);
    for _ in 0..128 {
        assert_eq!(
            black_box(&spec).run(black_box(&object)),
            Some(Term::int(11))
        );
    }
    let stats = region.change();

    assert_eq!(
        stats.allocations, 0,
        "warmed match-spec binding storage must be reused across rows"
    );
    assert_eq!(
        stats.reallocations, 0,
        "warmed match-spec binding storage must not grow across rows"
    );
}

fn assert_recycled_bindings_are_reset_between_clauses() {
    let rejecting = tuple(vec![
        tuple(vec![atom("$1"), atom("$2")]),
        list(vec![tuple(vec![atom("=:="), atom("$1"), Term::int(-1)])]),
        list(vec![atom("$2")]),
    ]);
    let accepting = tuple(vec![
        tuple(vec![atom("$2"), atom("$1")]),
        list(Vec::new()),
        list(vec![atom("$1")]),
    ]);
    let spec = compile_match_spec(&list(vec![rejecting, accepting])).expect("compile match spec");

    assert_eq!(
        spec.run(&tuple(vec![Term::int(7), Term::int(11)])),
        Some(Term::int(11))
    );
}
