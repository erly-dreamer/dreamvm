//! Property tests for BEAM term ordering invariants.
//!
//! These tests use `proptest` to verify that `Term`'s `Ord` implementation
//! satisfies the algebraic properties required of a total order.
//!
//! The term generator covers the v0.1 variant set: Int, Float, Atom, Nil,
//! Tuple, Cons cells, and a small fixed set of Pid, Ref, and Port values.
//! Map and Binary are not generated here; they are deferred to v0.2.
//!
//! # TODO(post-test-harness)
//!
//! Differential oracle tests for BEAM term ordering belong here once
//! `dreamvm-test-harness` ships (`cargo xtask gen-term-oracle` generates
//! oracle fixtures under `tests/fixtures/`). The oracle will compare
//! DREAM's ordering against a pinned OTP instance on a curated input set
//! covering small integers, atoms in lexicographic order, and mixed-type
//! comparisons. Do not block the current tests on the oracle -- they check
//! algebraic invariants that hold regardless of the BEAM reference.

use dreamvm_term::{Pid, Port, Ref, Repr, Term};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Identity term helpers
// ---------------------------------------------------------------------------

fn make_pid_term(node: &str, id: u32, serial: u32, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Pid::new(node_atom, id, serial, creation);
    Term::from(Pid::new(inner))
}

fn make_ref_term(node: &str, creation: u32, ids: &[u32]) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Ref::new(node_atom, creation, ids).expect("valid ref");
    Term::from(Ref::new(inner))
}

fn make_port_term(node: &str, id: u64, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Port::new(node_atom, id, creation);
    Term::from(Port::new(inner))
}

// ---------------------------------------------------------------------------
// Term strategy
// ---------------------------------------------------------------------------

/// Maximum nesting depth for recursive term generation.
///
/// Deep nesting blows the stack in proptest shrinking; 3 is deep enough
/// to exercise tuple-of-tuple and cons-chain cases.
const MAX_DEPTH: u32 = 3;

/// Proptest strategy for generating arbitrary `Term` values.
///
/// Covers Int, Float, Atom (small fixed set), Nil, Tuple (arity 0-4),
/// Cons, and a small fixed set of Pid / Ref / Port values. Identity
/// types use fabricated constants so ordering between them is
/// deterministic and exercises the field-order rules (Critical #1-#3).
fn term_strategy() -> impl Strategy<Value = Term> {
    term_strategy_depth(MAX_DEPTH)
}

fn term_strategy_depth(depth: u32) -> impl Strategy<Value = Term> {
    // Leaf strategies.
    let int_strat = any::<i64>().prop_map(Term::from);
    let float_strat = any::<f64>().prop_map(Term::from);

    // Small fixed atom set so ordering between atoms is deterministic.
    let atom_names = ["a", "b", "c", "ok", "error", "true", "false"];
    let atom_strat = (0..atom_names.len()).prop_map(move |i| {
        let name = atom_names[i];
        let atom = name.parse::<erly_symbols::Atom>().expect("valid atom");
        let idx = dreamvm_term::AtomIndex::pack(atom, i as u32, 0);
        Term::from(idx)
    });
    let nil_strat = Just(Term(Repr::Nil));

    // Small fixed Pid set: two nodes, two serials, two ids.
    // Exercises serial-first ordering (Critical #1).
    let pid_fixtures: Vec<Term> = vec![
        make_pid_term("nonode@nohost", 0, 0, 0),
        make_pid_term("nonode@nohost", 1, 0, 0),
        make_pid_term("nonode@nohost", 0, 1, 0),
        make_pid_term("nonode@nohost", 1, 1, 0),
    ];
    let pid_strat = (0..pid_fixtures.len()).prop_map(move |i| pid_fixtures[i].clone());

    // Small fixed Ref set: exercises high-to-low word ordering (Critical #2).
    let ref_fixtures: Vec<Term> = vec![
        make_ref_term("nonode@nohost", 0, &[1]),
        make_ref_term("nonode@nohost", 0, &[2]),
        make_ref_term("nonode@nohost", 0, &[1, 0]), // same as [1] after zero-strip
        make_ref_term("nonode@nohost", 0, &[1, 2]),
    ];
    let ref_strat = (0..ref_fixtures.len()).prop_map(move |i| ref_fixtures[i].clone());

    // Small fixed Port set: exercises node-then-id ordering (Critical #3).
    let port_fixtures: Vec<Term> = vec![
        make_port_term("nonode@nohost", 1, 0),
        make_port_term("nonode@nohost", 2, 0),
        // Different creation, same node and id: should compare Equal.
        make_port_term("nonode@nohost", 1, 99),
    ];
    let port_strat = (0..port_fixtures.len()).prop_map(move |i| port_fixtures[i].clone());

    let leaf = prop_oneof![
        int_strat,
        float_strat,
        atom_strat,
        nil_strat,
        pid_strat,
        ref_strat,
        port_strat,
    ];

    if depth == 0 {
        return leaf.boxed();
    }

    // Recursive strategies.
    let tuple_strat = prop::collection::vec(term_strategy_depth(depth - 1), 0..4)
        .prop_map(|elems| Term(Repr::Tuple(elems)));

    let cons_strat = (
        term_strategy_depth(depth - 1),
        term_strategy_depth(depth - 1),
    )
        .prop_map(|(h, t)| Term(Repr::Cons(Box::new((h, t)))));

    prop_oneof![leaf, tuple_strat, cons_strat].boxed()
}

// ---------------------------------------------------------------------------
// Property: reflexivity -- a.cmp(a) == Equal
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn ordering_is_reflexive(t in term_strategy()) {
        let cmp = t.cmp(&t.clone());
        prop_assert_eq!(cmp, std::cmp::Ordering::Equal,
            "reflexivity violated");
    }
}

// ---------------------------------------------------------------------------
// Property: antisymmetry -- a <= b and b <= a => a == b
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn ordering_is_antisymmetric(a in term_strategy(), b in term_strategy()) {
        if a <= b && b <= a.clone() {
            prop_assert_eq!(a, b,
                "antisymmetry violated: a <= b and b <= a but a != b");
        }
    }
}

// ---------------------------------------------------------------------------
// Property: transitivity -- a <= b and b <= c => a <= c
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn ordering_is_transitive(
        a in term_strategy(),
        b in term_strategy(),
        c in term_strategy(),
    ) {
        if a <= b && b <= c.clone() {
            prop_assert!(a <= c,
                "transitivity violated: a <= b and b <= c but !(a <= c)");
        }
    }
}

// ---------------------------------------------------------------------------
// Property: totality -- either a <= b or b <= a (total order)
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn ordering_is_total(a in term_strategy(), b in term_strategy()) {
        let a_le_b = a <= b;
        let b_le_a = b <= a.clone();
        prop_assert!(a_le_b || b_le_a,
            "totality violated: neither a <= b nor b <= a");
    }
}

// ---------------------------------------------------------------------------
// Property: consistency -- cmp(t, t.clone()) == Equal and t == t.clone()
//
// Under the new =:= Eq semantics:
// - For numeric types, t.clone() has the same type and same value, so
//   cmp == Equal and == true both hold.
// - For identity types (Ref/Pid/Port), cmp == Equal and Eq is cmp == Equal.
// - This verifies reflexivity of both Ord and Eq together.
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn ordering_equal_consistent_with_eq(t in term_strategy()) {
        let t2 = t.clone();
        let cmp = t.cmp(&t2);
        prop_assert_eq!(cmp, std::cmp::Ordering::Equal,
            "cmp(t, t.clone()) should be Equal");
        prop_assert_eq!(t, t2, "t != t.clone() for the same term");
    }
}
