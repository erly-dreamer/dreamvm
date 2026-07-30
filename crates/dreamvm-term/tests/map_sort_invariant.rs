//! C.6 - Repr::Map sort-invariant proptest.
//!
//! Asserts that any `Repr::Map` built via DREAM's available public
//! constructor has its key-value pairs in strictly ascending BEAM term order
//! with no duplicate keys.
//!
//! ## Scope note
//!
//! `SortedMap::new` owns the canonical unsorted-pair construction path. These
//! tests exercise its strict key ordering, exact last-value-wins duplicate
//! semantics, and reuse of the caller's vector allocation.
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
//! 3. Proptest: `SortedMap::new` matches an ordered last-write-wins model.
//! 4. The safe constructor retains its input vector allocation.

use std::collections::BTreeMap;

use dreamvm_term::{AtomIndex, ReprView, SortedMap, Term};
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
    // SAFETY: sort_by immediately above establishes strictly ascending key
    // order; the dedup loop above guarantees no duplicate keys.
    Term::map_from_sorted_unchecked(deduped)
}

// ---------------------------------------------------------------------------
// Proptest: a map built in sorted order satisfies the invariant
// ---------------------------------------------------------------------------

proptest! {
    /// `SortedMap::new` is equivalent to ordered insertion into a map: keys
    /// sort strictly and each later duplicate replaces the earlier value.
    #[test]
    fn sorted_map_new_matches_last_value_wins_model(
        pairs in proptest::collection::vec((any::<i16>(), any::<i64>()), 0..=64)
    ) {
        let terms: Vec<_> = pairs
            .iter()
            .map(|(key, value)| (Term::from(*key as i64), Term::from(*value)))
            .collect();
        let expected: Vec<_> = pairs
            .into_iter()
            .map(|(key, value)| (Term::from(key as i64), Term::from(value)))
            .collect::<BTreeMap<_, _>>()
            .into_iter()
            .collect();

        prop_assert_eq!(SortedMap::new(terms).into_vec(), expected);
    }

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
        if let ReprView::Map(kv) = t.view() {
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
        if let ReprView::Map(kv) = t.view() {
            prop_assert!(is_map_sorted(kv), "empty map is trivially sorted");
        }
    }

    /// A single-pair map trivially satisfies the invariant.
    #[test]
    fn singleton_map_satisfies_invariant(k in key_strategy(), v in value_strategy()) {
        let t = Term::map_from_pairs(vec![(k, v)]);
        if let ReprView::Map(kv) = t.view() {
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
    if let ReprView::Map(kv) = t.view() {
        assert!(is_map_sorted(kv), "deduped+sorted map satisfies invariant");
        assert_eq!(kv.len(), 2, "one 'b' key after dedup");
        // 'a' < 'b' in atom order.
        assert_eq!(kv[0].0, atom_term("a"));
        assert_eq!(kv[1].0, atom_term("b"));
    } else {
        panic!("not a map");
    }
}

// ---------------------------------------------------------------------------
// Safe-path: map_from_pairs sorts unsorted input
// ---------------------------------------------------------------------------

/// `map_from_pairs` must accept unsorted input and produce a correctly-sorted
/// map, making it safe for callers that cannot prove the input order.
#[test]
fn map_from_pairs_sorts_unsorted_input() {
    // Reverse-sorted: [c, b, a] -- deliberately wrong order.
    let unsorted = vec![
        (atom_term("c"), Term::from(3i64)),
        (atom_term("b"), Term::from(2i64)),
        (atom_term("a"), Term::from(1i64)),
    ];
    let t = Term::map_from_pairs(unsorted);
    if let ReprView::Map(kv) = t.view() {
        assert!(
            is_map_sorted(kv),
            "map_from_pairs must produce a sorted map regardless of input order"
        );
        assert_eq!(kv.len(), 3);
        assert_eq!(kv[0].0, atom_term("a"));
        assert_eq!(kv[1].0, atom_term("b"));
        assert_eq!(kv[2].0, atom_term("c"));
    } else {
        panic!("not a map");
    }
}

/// `map_from_pairs` deduplicates with last-value-wins semantics.
#[test]
fn map_from_pairs_deduplicates_last_value_wins() {
    let pairs = vec![
        (atom_term("x"), Term::from(1i64)),
        (atom_term("y"), Term::from(10i64)),
        (atom_term("x"), Term::from(2i64)), // second 'x' wins
    ];
    let t = Term::map_from_pairs(pairs);
    if let ReprView::Map(kv) = t.view() {
        assert!(is_map_sorted(kv));
        assert_eq!(kv.len(), 2, "duplicate 'x' collapsed");
        // Find 'x' and verify value is 2 (last write wins).
        let x_val = kv
            .iter()
            .find(|(k, _)| *k == atom_term("x"))
            .map(|(_, v)| v);
        assert_eq!(
            x_val,
            Some(&Term::from(2i64)),
            "last value for 'x' must win"
        );
    } else {
        panic!("not a map");
    }
}

/// Deduplication must retain the caller's backing allocation rather than
/// replacing it with a second vector sized to the input length.
#[test]
fn sorted_map_new_reuses_input_vector_allocation() {
    let mut pairs = Vec::with_capacity(64);
    for value in 0..32 {
        pairs.push((Term::from(value % 8), Term::from(value)));
    }
    let input_address = pairs.as_ptr() as usize;
    let input_capacity = pairs.capacity();

    let pairs = SortedMap::new(pairs).into_vec();

    assert_eq!(pairs.as_ptr() as usize, input_address);
    assert_eq!(pairs.capacity(), input_capacity);
    assert_eq!(pairs.len(), 8);
    for (key, value) in pairs {
        assert_eq!(value, Term::from(24 + key.as_int().expect("integer key")));
    }
}

// ---------------------------------------------------------------------------
// map_from_sorted_unchecked: caller-guaranteed path panics on bad input
// ---------------------------------------------------------------------------

/// `map_from_sorted_unchecked` panics in both debug and release builds when
/// the invariant is violated, providing a hard failure rather than silent
/// map corruption.
#[test]
#[should_panic(expected = "strictly-ascending")]
fn map_from_sorted_unchecked_panics_on_unsorted_input() {
    // Reversed input violates the caller contract.
    let _ = Term::map_from_sorted_unchecked(vec![
        (atom_term("z"), Term::from(99i64)),
        (atom_term("a"), Term::from(1i64)),
    ]);
}
