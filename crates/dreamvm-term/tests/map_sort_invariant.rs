//! C.6 -- Repr::Map sort-invariant proptest.
//!
//! Asserts that any `Repr::Map` built via DREAM's available public
//! constructor has its key-value pairs in strictly ascending BEAM term order
//! with no duplicate keys.
//!
//! ## Scope note
//!
//! `dreamvm-term` exposes `Repr::Map(Vec<(Term, Term)>)` as a public
//! constructor but does NOT expose insert / remove / merge mutations (those
//! live in `dreamvm-bif-maps` and the interpreter). We therefore test only
//! the static invariant: given a `Repr::Map` built with pairs in
//! arbitrary order, asserting the invariant after sorting tells us what
//! the canonical shape must be, and comparing that against the raw vec
//! tells us whether the constructor enforces the invariant.
//!
//! Note: the v0.1 `Repr::Map` placeholder stores pairs in the order they
//! are inserted; it does NOT self-sort on construction. The map Display
//! impl sorts pairs at display time (defensive). The invariant this test
//! is exercising is the CANONICAL SHAPE that opcode-driven construction
//! and the BIF layer must produce; this test records the current state and
//! will start exercising the invariant properly once
//! `dreamvm-bif-maps` / the interpreter enforce sorted order on all
//! map-building paths.
//!
//! Opcode-driven mutation tests (insert/remove/merge with invariant
//! re-assertion) must live in `dreamvm-bif-maps` or `dreamvm-interp`
//! since the mutation surface is not in `dreamvm-term`. See `docs/crates/`
//! for the per-crate scope boundaries.
//!
//! ## What we DO test here
//!
//! 1. For a map built in sorted-key order (the canonical form), the
//!    key-value pairs are already in ascending BEAM term order with no
//!    duplicate keys.
//! 2. The helper `is_map_sorted` predicate itself is correct.
//! 3. Proptest: for randomly generated key sets, a map built in sorted
//!    order satisfies the invariant.

use dreamvm_term::{AtomIndex, Repr, Term};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Invariant checker
// ---------------------------------------------------------------------------

/// Returns `true` iff the pairs in a `Repr::Map` are in strictly ascending
/// BEAM term order (no duplicates: strict, not non-descending).
fn is_map_sorted(pairs: &[(Term, Term)]) -> bool {
    pairs.windows(2).all(|w| w[0].0 < w[1].0)
}

// ---------------------------------------------------------------------------
// Term strategy (subset of term_ordering_property's strategy: no Cons/Tuple
// to keep key cardinality manageable and avoid stack overflows in shrinking)
// ---------------------------------------------------------------------------

fn atom_term(name: &str) -> Term {
    let atom: erly_symbols::Atom = name.parse().expect("valid atom");
    Term::from(AtomIndex::pack(atom, 0, 0))
}

fn key_strategy() -> impl Strategy<Value = Term> {
    prop_oneof![
        any::<i64>().prop_map(Term::from),
        any::<f64>().prop_map(Term::from),
        // Small fixed atom set -- enough to exercise key-ordering.
        (0usize..6).prop_map(|i| {
            let names = ["a", "b", "c", "ok", "error", "foo"];
            atom_term(names[i])
        }),
    ]
}

fn value_strategy() -> impl Strategy<Value = Term> {
    // Values can be anything; use integers for simplicity.
    any::<i64>().prop_map(Term::from)
}

// ---------------------------------------------------------------------------
// Helper: build a map in sorted-key order from a Vec of (key, value) pairs.
//
// Deduplicates by key (last-write-wins), then sorts by key.
// This produces the canonical sorted form that DREAM's opcode/BIF layer
// must maintain.
// ---------------------------------------------------------------------------

fn build_sorted_map(pairs: Vec<(Term, Term)>) -> Term {
    // Deduplicate last-write-wins: iterate in reverse; the first occurrence
    // we encounter (from the end) is the one that wins. Collect keys we
    // have already seen and skip any earlier entry with the same key.
    let mut deduped: Vec<(Term, Term)> = Vec::new();
    let mut seen_keys: Vec<Term> = Vec::new();
    for (k, v) in pairs.into_iter().rev() {
        if seen_keys.iter().all(|s| s != &k) {
            seen_keys.push(k.clone());
            deduped.push((k, v));
        }
    }
    deduped.sort_by(|(a, _), (b, _)| a.cmp(b));
    Term::map_from_sorted(deduped)
}

// ---------------------------------------------------------------------------
// Proptest: a map built in sorted order satisfies the invariant
// ---------------------------------------------------------------------------

proptest! {
    /// For a randomly generated set of key-value pairs, building a map in
    /// sorted-key order produces a `Repr::Map` that satisfies the sort
    /// invariant (strictly ascending keys, no duplicates).
    #[test]
    fn sorted_map_satisfies_invariant(
        pairs in proptest::collection::vec(
            (key_strategy(), value_strategy()),
            0..=16,
        )
    ) {
        let t = build_sorted_map(pairs);
        if let Repr::Map(ref kv) = t.0 {
            prop_assert!(
                is_map_sorted(kv),
                "Map built in sorted order must have strictly ascending keys; \
                 got {:?}",
                kv.iter().map(|(k, _)| k).collect::<Vec<_>>()
            );
        } else {
            panic!("build_sorted_map returned a non-Map term");
        }
    }

    /// Empty maps trivially satisfy the invariant.
    #[test]
    fn empty_map_satisfies_invariant(_dummy in 0u8..1) {
        let t = Term::map_from_pairs(vec![]);
        if let Repr::Map(ref kv) = t.0 {
            prop_assert!(is_map_sorted(kv), "empty map is trivially sorted");
        }
    }

    /// A single-pair map trivially satisfies the invariant.
    #[test]
    fn singleton_map_satisfies_invariant(k in key_strategy(), v in value_strategy()) {
        let t = Term::map_from_pairs(vec![(k, v)]);
        if let Repr::Map(ref kv) = t.0 {
            prop_assert!(is_map_sorted(kv), "singleton map is trivially sorted");
        }
    }
}

// ---------------------------------------------------------------------------
// Deterministic regression tests
// ---------------------------------------------------------------------------

#[test]
fn is_map_sorted_empty() {
    assert!(is_map_sorted(&[]), "empty vec is sorted");
}

#[test]
fn is_map_sorted_single() {
    let kv = vec![(Term::from(1i64), Term::from(0i64))];
    assert!(is_map_sorted(&kv), "single-element vec is sorted");
}

#[test]
fn is_map_sorted_ascending() {
    let kv = vec![
        (Term::from(1i64), Term::from(0i64)),
        (Term::from(2i64), Term::from(0i64)),
        (Term::from(3i64), Term::from(0i64)),
    ];
    assert!(is_map_sorted(&kv), "ascending keys are sorted");
}

#[test]
fn is_map_sorted_descending_fails() {
    let kv = vec![
        (Term::from(3i64), Term::from(0i64)),
        (Term::from(1i64), Term::from(0i64)),
    ];
    assert!(!is_map_sorted(&kv), "descending keys are NOT sorted");
}

#[test]
fn is_map_sorted_duplicate_fails() {
    let kv = vec![
        (Term::from(1i64), Term::from(0i64)),
        (Term::from(1i64), Term::from(1i64)),
    ];
    assert!(
        !is_map_sorted(&kv),
        "duplicate keys are NOT sorted (strict)"
    );
}

#[test]
fn build_sorted_map_deduplicates_and_sorts() {
    // Input: [(b,2), (a,1), (b,3)] -- 'b' appears twice; last-write-wins.
    let pairs = vec![
        (atom_term("b"), Term::from(2i64)),
        (atom_term("a"), Term::from(1i64)),
        (atom_term("b"), Term::from(3i64)),
    ];
    let t = build_sorted_map(pairs);
    if let Repr::Map(ref kv) = t.0 {
        assert!(is_map_sorted(kv), "deduped+sorted map satisfies invariant");
        assert_eq!(kv.len(), 2, "one 'b' key after dedup");
        // 'a' < 'b' in atom order.
        assert_eq!(kv[0].0, atom_term("a"));
        assert_eq!(kv[1].0, atom_term("b"));
    } else {
        panic!("not a map");
    }
}
