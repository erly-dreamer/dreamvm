//! Property tests for BEAM term ordering invariants.
//!
//! These tests use `proptest` to verify that `Term`'s `Ord` implementation
//! satisfies the algebraic properties required of a total order.
//!
//! The term generator covers Int, Float, Atom, Nil, Tuple, Cons cells, Fun,
//! Map, and a small fixed set of Pid, Ref, and Port values. Binary is not
//! generated here.
//!
//! ## Map coverage
//!
//! Maps are generated at both representations (the flat sorted-pair form and,
//! via a filler-padded strategy, the hash-array form past the 32-entry limit)
//! and are checked twice: once by the order laws below, and once against an
//! independent model of the BEAM rule -- size, then the key sets in ascending
//! term order, then the values in ascending key order. One model property
//! draws its two maps independently, for reach; the other draws them at the
//! same size, which is where the key and value phases are forced to decide.
//!
//! The generated atom keys are interned in the reverse of their name order, so
//! each one's process-global registry index contradicts its name rank. That is
//! what lets the model properties tell atom-name order apart from an internal
//! index order: a comparator that consulted the index fails both of them.
//! Map construction invariants live in `map_sort_invariant.rs` and the
//! OTP-pinned vectors in `map_ordering_oracle.rs`.
//!
//! ## Fun coverage (C.7)
//!
//! `Repr::Fun` is included in the generator. `FunClosure` is constructed via
//! its public fields (all fields are `pub`). Module, function, arity, env,
//! index, and old_uniq are varied to exercise the Fun-vs-Fun ordering arms
//! in `Term::cmp` as well as cross-type (Fun vs other rank) transitions.
//! The `fun_label` field is set to 0 throughout (it is not consulted during
//! ordering, only during dispatch).
//!
//! # Differential coverage
//!
//! These property tests verify the algebraic order invariants, which hold
//! regardless of the BEAM reference. Cross-type BEAM ordering (number vs
//! atom vs ref vs pid vs tuple vs ...) is verified differentially against
//! the pinned OTP through real `.beam` execution in the dreamvm-interp and
//! dreamvm-bif-erlang C2 oracles. There is no standalone term-ordering
//! oracle generator.

use dreamvm_term::{AtomIndex, FunClosure, FunKind, Pid, Port, Ref, ReprView, Term};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Identity term helpers
// ---------------------------------------------------------------------------

fn make_pid_term(node: &str, id: u32, serial: u32, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Pid::new(node_atom, id, serial, creation);
    Term::from(Pid::external(inner))
}

fn make_ref_term(node: &str, creation: u32, ids: &[u32]) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Ref::new(node_atom, creation, ids).expect("valid ref");
    Term::from(Ref::external(inner))
}

fn make_port_term(node: &str, id: u64, creation: u32) -> Term {
    let node_atom = node.parse::<erly_symbols::Atom>().expect("valid atom");
    let inner = erly_symbols::Port::new(node_atom, id, creation);
    Term::from(Port::external(inner))
}

fn make_atom_index(name: &str) -> AtomIndex {
    AtomIndex::pack(
        name.parse::<erly_symbols::Atom>().expect("valid atom"),
        0,
        0,
    )
}

/// Build a `Term::fun` from module name, function name, arity, index, old_uniq,
/// and an env vector. `fun_label` is always 0 (not consulted in ordering).
fn make_fun_term(
    module: &str,
    function: &str,
    arity: u32,
    index: u32,
    old_uniq: u32,
    env: Vec<Term>,
) -> Term {
    Term::fun(FunClosure {
        module: make_atom_index(module),
        function: make_atom_index(function),
        arity,
        fun_label: 0,
        env,
        index,
        old_index: index as i32,
        old_uniq,
        // Property test funs have no module MD5 (hand-constructed).
        new_uniq: None,
        // The ordering property generator exercises local closures; external
        // funs follow a distinct (module -> function -> arity) chain covered
        // by the unit tests in `term.rs`.
        kind: FunKind::Local,
        creator: None,
    })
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
    let nil_strat = Just(Term::nil());

    // Small fixed Pid set: two serials, two ids, and two creations.
    // Exercises serial-first ordering and CMP_NODES creation identity.
    let pid_fixtures: Vec<Term> = vec![
        make_pid_term("nonode@nohost", 0, 0, 0),
        make_pid_term("nonode@nohost", 1, 0, 0),
        make_pid_term("nonode@nohost", 0, 1, 0),
        make_pid_term("nonode@nohost", 1, 1, 0),
        make_pid_term("nonode@nohost", 1, 1, 99),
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

    // Small fixed Port set: exercises node-then-creation-then-id ordering.
    let port_fixtures: Vec<Term> = vec![
        make_port_term("nonode@nohost", 1, 0),
        make_port_term("nonode@nohost", 2, 0),
        // Different creation, same node and id: distinct node incarnation.
        make_port_term("nonode@nohost", 1, 99),
    ];
    let port_strat = (0..port_fixtures.len()).prop_map(move |i| port_fixtures[i].clone());

    // Fun strategy (C.7): vary module, function, arity, env length and content,
    // index, and old_uniq. fun_label is always 0 (not used in ordering).
    //
    // Module and function names come from a small fixed set so ordering
    // between funs is deterministic and exercises all field-level comparison
    // arms in Term::cmp for Fun (module -> function -> arity -> env_len -> env).
    //
    // OTP source: `erts/emulator/beam/utils.c` ~line 2300 -- funs are ordered
    // structurally (ErlFunEntry fields). DREAM uses module, function, arity,
    // env length, env elements as the structural key.
    let mod_names = ["m", "n", "mymod"];
    let fun_names = ["f", "g", "myfun", "loop"];
    let fun_strat = (
        0..mod_names.len(),                                                 // module index
        0..fun_names.len(),                                                 // function index
        0u32..4,                                                            // arity
        0u32..4,                                                            // index
        0u32..4,                                                            // old_uniq
        proptest::collection::vec(any::<i64>().prop_map(Term::from), 0..3), // env
    )
        .prop_map(move |(mi, fi, arity, index, old_uniq, env)| {
            make_fun_term(mod_names[mi], fun_names[fi], arity, index, old_uniq, env)
        });

    let leaf = prop_oneof![
        int_strat,
        float_strat,
        atom_strat,
        nil_strat,
        pid_strat,
        ref_strat,
        port_strat,
        fun_strat,
    ];

    if depth == 0 {
        return leaf.boxed();
    }

    // Recursive strategies.
    let tuple_strat =
        prop::collection::vec(term_strategy_depth(depth - 1), 0..4).prop_map(Term::tuple);

    let cons_strat = (
        term_strategy_depth(depth - 1),
        term_strategy_depth(depth - 1),
    )
        .prop_map(|(h, t)| Term::cons(h, t));

    prop_oneof![leaf, tuple_strat, cons_strat, map_strategy_depth(depth - 1)].boxed()
}

// ---------------------------------------------------------------------------
// Map strategy
// ---------------------------------------------------------------------------

/// Keys drawn from a pool small enough that two generated maps often share
/// most of their keys -- the shape where the key phase and the value phase
/// actually decide something.
///
/// The atom keys are listed in the REVERSE of their name order and interned
/// here in that order, so each one's process-global registry index is the
/// opposite of its name rank. That disagreement is what lets the model
/// property below tell atom-name order apart from an internal index order; a
/// comparator that consulted the index would fail it. The pool also mixes
/// ranks, so the atom run has neighbours on both sides.
/// Atoms dominate the pool because they are the keys whose two candidate
/// orders differ; the other ranks are there to give the atom run neighbours
/// on both sides.
fn map_key_strategy() -> impl Strategy<Value = Term> {
    let atom_keys: Vec<Term> = ["zz", "yy", "mm", "bb", "aa"]
        .iter()
        .map(|name| Term::atom(name.parse::<erly_symbols::Atom>().expect("valid atom")))
        .collect();

    prop_oneof![
        6 => (0..atom_keys.len()).prop_map(move |i| atom_keys[i].clone()),
        1 => (0i64..3).prop_map(Term::int),
        1 => Just(Term::float(1.0)),
        1 => Just(Term::nil()),
        1 => Just(Term::tuple(vec![Term::int(1)])),
    ]
}

/// Maps of 0-6 entries whose values are arbitrary terms of the given depth.
///
/// `pad` promotes the map past `MAP_SMALL_MAP_LIMIT` with filler keys shared
/// by every padded map, so the hash-array representation is exercised by the
/// same properties without changing which keys actually decide a comparison.
fn map_strategy_depth(depth: u32) -> impl Strategy<Value = Term> {
    let value_strategy = if depth == 0 {
        any::<i64>().prop_map(Term::from).boxed()
    } else {
        term_strategy_depth(depth).boxed()
    };

    (
        prop::collection::vec((map_key_strategy(), value_strategy), 0..7),
        any::<bool>(),
    )
        .prop_map(|(pairs, pad)| build_map(pairs, pad))
}

fn build_map(mut pairs: Vec<(Term, Term)>, pad: bool) -> Term {
    if pad {
        pairs.extend((100i64..140).map(|n| (Term::int(n), Term::int(n))));
    }
    Term::map_from_pairs(pairs)
}

/// Two maps built from the same entry count and the same padding decision.
///
/// Drawing the operands independently makes the size check decide most pairs,
/// which hides both the key phase and the value phase. Sharing the length and
/// the padding flag puts the interesting comparisons in reach; duplicate keys
/// can still shrink one side, which is a size case the property also wants.
fn same_size_map_pair() -> impl Strategy<Value = (Term, Term)> {
    (1usize..5, any::<bool>()).prop_flat_map(|(size, pad)| {
        let entries =
            || prop::collection::vec((map_key_strategy(), (0i64..3).prop_map(Term::int)), size);
        (entries(), entries())
            .prop_map(move |(left, right)| (build_map(left, pad), build_map(right, pad)))
    })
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

// ---------------------------------------------------------------------------
// Property: map ordering matches an independent model of the BEAM rule
// ---------------------------------------------------------------------------

/// The BEAM map rule, written out directly: size, then the key sets compared
/// in ascending term order, then the values in ascending key order.
///
/// Compound structure (map, tuple, list) is modelled so a nested map is
/// checked by the model rather than by the implementation under test; leaves
/// delegate to `Term::cmp`, whose non-map arms are pinned by
/// `term_ordering_differential.rs`.
fn model_cmp(a: &Term, b: &Term) -> std::cmp::Ordering {
    use std::cmp::Ordering;

    match (model_pairs(a), model_pairs(b)) {
        (Some(mut left), Some(mut right)) => {
            let size = left.len().cmp(&right.len());
            if size != Ordering::Equal {
                return size;
            }
            left.sort_by(|x, y| model_cmp(&x.0, &y.0));
            right.sort_by(|x, y| model_cmp(&x.0, &y.0));
            for (x, y) in left.iter().zip(right.iter()) {
                let keys = model_cmp(&x.0, &y.0);
                if keys != Ordering::Equal {
                    return keys;
                }
            }
            for (x, y) in left.iter().zip(right.iter()) {
                let values = model_cmp(&x.1, &y.1);
                if values != Ordering::Equal {
                    return values;
                }
            }
            Ordering::Equal
        }
        (Some(_), None) | (None, Some(_)) => a.cmp(b),
        (None, None) => match (a.view(), b.view()) {
            (ReprView::Tuple(left), ReprView::Tuple(right)) => left
                .len()
                .cmp(&right.len())
                .then_with(|| model_slice_cmp(left, right)),
            (ReprView::Cons(left_head, left_tail), ReprView::Cons(right_head, right_tail)) => {
                model_cmp(left_head, right_head).then_with(|| model_cmp(left_tail, right_tail))
            }
            _ => a.cmp(b),
        },
    }
}

fn model_slice_cmp(left: &[Term], right: &[Term]) -> std::cmp::Ordering {
    for (x, y) in left.iter().zip(right.iter()) {
        let element = model_cmp(x, y);
        if element != std::cmp::Ordering::Equal {
            return element;
        }
    }
    std::cmp::Ordering::Equal
}

/// The map's associations, in whatever order the representation stores them.
fn model_pairs(term: &Term) -> Option<Vec<(Term, Term)>> {
    match term.view() {
        ReprView::Map(pairs) => Some(pairs.as_slice().to_vec()),
        ReprView::HamtMap(map) => Some(
            map.iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
        _ => None,
    }
}

proptest! {
    /// Independently drawn maps, which reach nesting and every rank of key and
    /// value but are usually separated by size alone.
    #[test]
    fn map_ordering_matches_the_beam_rule(
        a in map_strategy_depth(2),
        b in map_strategy_depth(2),
    ) {
        prop_assert_eq!(a.cmp(&b), model_cmp(&a, &b),
            "map comparison must follow size -> keys in term order -> values in key order");
    }
}

proptest! {
    /// The same rule where it actually bites: two maps of the same size, so
    /// the key sequence and then the values have to decide.
    #[test]
    fn same_size_map_ordering_matches_the_beam_rule((a, b) in same_size_map_pair()) {
        prop_assert_eq!(a.cmp(&b), model_cmp(&a, &b),
            "equal-size maps must be ordered by their key sets in term order, \
             then by their values in that key order");
    }
}

proptest! {
    /// A map's comparison verdict cannot depend on the order its pairs were
    /// inserted in. This is what catches a comparator that walks the
    /// representation's storage order instead of imposing key order.
    #[test]
    fn map_ordering_is_independent_of_insertion_order(
        pairs in prop::collection::vec(
            (map_key_strategy(), any::<i64>().prop_map(Term::from)),
            0..7,
        ),
        rotation in 0usize..7,
        other in map_strategy_depth(1),
    ) {
        // Rotation must not change WHICH associations the map holds, so drop
        // duplicate keys first: `map_from_pairs` is last-value-wins, and a
        // rotation would otherwise elect a different winner.
        let mut seen: Vec<Term> = Vec::new();
        let pairs: Vec<(Term, Term)> = pairs
            .into_iter()
            .filter(|(key, _)| {
                if seen.contains(key) {
                    false
                } else {
                    seen.push(key.clone());
                    true
                }
            })
            .collect();

        let straight = Term::map_from_pairs(pairs.clone());
        let rotated: Vec<(Term, Term)> = if pairs.is_empty() {
            Vec::new()
        } else {
            let split = rotation % pairs.len();
            pairs[split..].iter().chain(pairs[..split].iter()).cloned().collect()
        };
        let rotated = Term::map_from_pairs(rotated);

        prop_assert_eq!(straight.cmp(&rotated), std::cmp::Ordering::Equal,
            "the same associations in a different insertion order must compare equal");
        prop_assert_eq!(straight.cmp(&other), rotated.cmp(&other),
            "insertion order must not change how a map compares to a third term");
    }
}

// ---------------------------------------------------------------------------
// Regression: deep cons chains must not overflow the Rust thread stack.
//
// Before the iterative Hash/Eq/Ord fixes, Term::hash, Term::eq, and Term::cmp
// all recursed on the cons tail -- one Rust frame per list element. The GC
// HashSet change (ff533f39) builds a HashSet<&Term> from the root set and
// calls hash + eq on every heap term; a long list in a root register caused
// an immediate stack overflow during Phoenix boot (see issue #197).
//
// These tests exercise lists of 10_000 elements on the default test-thread
// stack (~2 MB). That depth previously required >80 MB (debug profile, ~8 KB
// per recursive hash/eq frame). The iterative impls keep per-iteration cost
// O(1) in stack space, making the stack budget independent of list length.
// ---------------------------------------------------------------------------

fn build_cons_chain(n: usize) -> Term {
    let mut t = Term::nil();
    for i in (0..n as i64).rev() {
        t = Term::cons(Term::int(i), t);
    }
    t
}

#[test]
fn deep_cons_hash_does_not_overflow() {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let list = build_cons_chain(10_000);
    let mut h = DefaultHasher::new();
    list.hash(&mut h);
    let _ = h.finish(); // just ensure it completes without overflow
}

#[test]
fn deep_cons_eq_does_not_overflow() {
    let a = build_cons_chain(10_000);
    let b = build_cons_chain(10_000);
    assert!(a == b, "two identical long lists must compare equal");
}

#[test]
fn deep_cons_cmp_does_not_overflow() {
    let a = build_cons_chain(10_000);
    let b = build_cons_chain(10_000);
    assert_eq!(
        a.cmp(&b),
        std::cmp::Ordering::Equal,
        "two identical long lists must compare Equal under Ord"
    );
}

#[test]
fn deep_cons_hashset_contains_does_not_overflow() {
    use std::collections::HashSet;
    let list = build_cons_chain(10_000);
    let mut set: HashSet<Term> = HashSet::new();
    set.insert(list.clone());
    assert!(
        set.contains(&list),
        "HashSet must find the long list it just inserted"
    );
}
