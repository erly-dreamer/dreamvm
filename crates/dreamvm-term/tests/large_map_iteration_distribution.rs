//! Large-map enumeration order: hash-distributed, self-consistent, and inert
//! for every ordered surface.
//!
//! `ets_SUITE:make_lm_with_dollar/3` (`lib/stdlib/test/ets_SUITE.erl` around
//! line 2180 in OTP-29.0.5) builds a map of integer keys plus the single atom
//! key `'$1'`, then does
//!
//! ```erlang
//! {KeysBefore, KeysAfter} =
//!     lists:splitwith(fun erlang:is_integer/1, maps:keys(Map)),
//! ```
//!
//! and doubles the map until `length(KeysBefore)` and `length(KeysAfter) - 1`
//! both exceed the flatmap size. The suite states its dependency openly:
//! "We rely on that fact that maps:keys return the keys in iteration order"
//! (:2120) and "Since the atom index of '$1' is used as hash, we cannot know
//! before the code is run where exactly it will be placed" (:2178).
//!
//! The helper therefore does not need any particular order. It needs a
//! hash-DISTRIBUTED order, one in which an atom key can land between integer
//! keys. DREAM used to sort every large-map enumeration into ascending term
//! order, so `'$1'` was always last, `KeysAfter` was always exactly `['$1']`,
//! the guard never passed, and the helper doubled forever until it exhausted
//! memory. Enumeration now walks the HAMT's own representation order.
//!
//! Exact sequence parity with C BEAM is not the bar and is not reachable:
//! `erts_map_hash` routes on `ihash_mix64` over the raw tagged word, so ERTS
//! places atom keys by atom-table index and its own order is VM-run-local.
//! The bar is that all enumeration surfaces agree, that the order is
//! hash-distributed rather than sorted, and that DREAM's own order is stable
//! from run to run -- which is why the store's `BuildHasher` is fixed rather
//! than `RandomState`.
//!
//! The ordered surfaces are deliberately unaffected and are locked below:
//! map comparison, the portable term hash behind `erlang:phash2/1,2`, and
//! small maps, which keep OTP's flat-map sorted layout.

use dreamvm_term::{HamtIterationSnapshot, Term, portable_hash};

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

/// Same shape as the suite's `FlatmapSize` threshold.
const FLATMAP_SIZE: usize = 32;

/// How many times the probe may double before giving up.
///
/// Eight doublings take the map from 64 to 8192 keys. Any hash-distributed
/// order satisfies the guard on the first or second attempt; sorted order
/// exhausts the whole budget.
const DOUBLING_BUDGET: usize = 8;

/// Enumerate a large map exactly as `erts_internal:map_next/3` does.
fn iteration_keys(map: &Term) -> Vec<Term> {
    let snapshot = match map
        .hamt_iteration_snapshot()
        .expect("the probe builds a large map")
    {
        HamtIterationSnapshot::Ready(snapshot) => snapshot,
        HamtIterationSnapshot::Building(mut builder) => loop {
            if let Some(snapshot) = builder.advance(64) {
                break snapshot;
            }
        },
    };
    snapshot.iter().map(|(key, _)| key.clone()).collect()
}

fn large_map_with_dollar(integer_keys: usize) -> Term {
    let mut pairs: Vec<(Term, Term)> = (0..integer_keys)
        .map(|index| {
            let key = Term::int(i64::try_from(index).expect("probe index fits i64"));
            (key.clone(), key)
        })
        .collect();
    pairs.push((atom("$1"), atom("a")));
    Term::map_from_pairs(pairs)
}

#[test]
fn large_map_enumeration_places_an_atom_key_among_integer_keys() {
    let mut integer_keys = FLATMAP_SIZE * 2;

    for attempt in 0..DOUBLING_BUDGET {
        let map = large_map_with_dollar(integer_keys);
        let keys = iteration_keys(&map);
        assert_eq!(
            keys.len(),
            integer_keys + 1,
            "every key must appear exactly once in the enumeration"
        );

        let split = keys
            .iter()
            .position(|key| !key.is_integer())
            .expect("the atom key is always present");
        let before = split;
        let after = keys.len() - split - 1;

        if before > FLATMAP_SIZE && after > FLATMAP_SIZE {
            return;
        }

        assert!(
            attempt + 1 < DOUBLING_BUDGET,
            "large-map enumeration never placed the atom key '$1' among the integer keys: \
             after {DOUBLING_BUDGET} doublings ({integer_keys} integer keys) the split is \
             {before} before / {after} after. ets_SUITE:make_lm_with_dollar/3 doubles until \
             both sides exceed {FLATMAP_SIZE}, so under this order it never terminates."
        );
        integer_keys *= 2;
    }
}

/// The consistency invariant the ascending sort was protecting.
///
/// `maps_SUITE:t_order_consistency` (`maps_SUITE.erl:662`) requires
/// `maps:keys/1`, `maps:values/1`, `maps:to_list/1`, the iterator, and map
/// comprehensions to agree pairwise. Whatever order replaces the sort must
/// keep every enumeration of the same map identical to itself.
///
/// Rebuilding an equal map from the same pair sequence must also reproduce the
/// same enumeration; that is what a fixed `BuildHasher` buys over
/// `RandomState`, and it is what makes DREAM's own recorded baselines stable.
#[test]
fn repeated_enumerations_of_one_large_map_agree() {
    for keys in [FLATMAP_SIZE * 2, 1_000] {
        let map = large_map_with_dollar(keys);
        let first = iteration_keys(&map);
        let second = iteration_keys(&map);
        assert_eq!(first, second, "one map must enumerate identically");

        let rebuilt = large_map_with_dollar(keys);
        assert_eq!(
            first,
            iteration_keys(&rebuilt),
            "two equal maps must enumerate identically"
        );
    }
}

// ---------------------------------------------------------------------------
// The ordered surfaces stay ordered
// ---------------------------------------------------------------------------

/// Comparison keeps ascending term order, which is a separate cached schedule.
///
/// BEAM orders two maps by size, then by their key sets in ascending term
/// order, then by the values in ascending key order
/// (`erts/emulator/beam/utils.c`, `erts_cmp_compound`, the `_TAG_HEADER_MAP`
/// arm). That verdict is built from `HamtCanonicalOrder`, not from the
/// enumeration snapshot, so moving enumeration off the sort must not move it.
#[test]
fn large_map_comparison_stays_in_ascending_term_order() {
    let smaller = large_map_with_dollar(FLATMAP_SIZE * 2);
    let bigger = large_map_with_dollar(FLATMAP_SIZE * 2 + 1);
    assert!(smaller < bigger, "a smaller map compares less");

    // Same size, one differing key: the verdict follows the smallest differing
    // key in term order, wherever the two maps happen to enumerate it.
    let base: Vec<(Term, Term)> = (0..FLATMAP_SIZE * 2)
        .map(|index| {
            let key = Term::int(i64::try_from(index).expect("probe index fits i64"));
            (key.clone(), key)
        })
        .collect();
    let mut low = base.clone();
    let mut high = base;
    low.push((atom("$1"), Term::int(0)));
    high.push((atom("$1"), Term::int(1)));
    let low = Term::map_from_pairs(low);
    let high = Term::map_from_pairs(high);
    assert!(
        low < high,
        "equal key sets order by value at the shared key"
    );

    // Equal maps stay equal and stay non-ordered against each other.
    let twin = large_map_with_dollar(FLATMAP_SIZE * 2);
    assert_eq!(smaller, twin);
    assert_eq!(smaller.cmp(&twin), std::cmp::Ordering::Equal);
}

/// `erlang:phash2/1,2` is enumeration-order independent.
///
/// OTP's `make_hash2` accumulates a map's pair hashes with an XOR, so the
/// visit order cannot reach the result. DREAM's portable hash does the same
/// over `for_each_map_pair`, which walks the HAMT in representation order --
/// this pins that the XOR, not a sort, is what makes it safe.
#[test]
fn portable_term_hash_ignores_large_map_enumeration_order() {
    let ascending = large_map_with_dollar(FLATMAP_SIZE * 4);
    let mut reversed_pairs: Vec<(Term, Term)> = (0..FLATMAP_SIZE * 4)
        .map(|index| {
            let key = Term::int(i64::try_from(index).expect("probe index fits i64"));
            (key.clone(), key)
        })
        .collect();
    reversed_pairs.reverse();
    reversed_pairs.insert(0, (atom("$1"), atom("a")));
    let reversed = Term::map_from_pairs(reversed_pairs);

    assert_eq!(ascending, reversed, "the probe builds two equal maps");
    assert_eq!(
        portable_hash::phash2(&ascending).expect("large maps hash"),
        portable_hash::phash2(&reversed).expect("large maps hash"),
        "phash2 must not depend on the pair visit order"
    );
}

/// Small maps keep OTP's flat-map layout: sorted, ascending, and unchanged.
///
/// A flat map is stored in ascending term order (`SortedMap`), so its
/// enumeration is its storage. Only the >32-entry HAMT changed.
#[test]
fn small_maps_still_enumerate_in_ascending_term_order() {
    let pairs: Vec<(Term, Term)> = (0..FLATMAP_SIZE)
        .rev()
        .map(|index| {
            let key = Term::int(i64::try_from(index).expect("probe index fits i64"));
            (key.clone(), key)
        })
        .collect();
    let map = Term::map_from_pairs(pairs);
    assert!(
        map.hamt_iteration_snapshot().is_none(),
        "a 32-entry map stays a flat map"
    );
    let dreamvm_term::ReprView::Map(sorted) = map.view() else {
        panic!("a 32-entry map stays a flat map");
    };
    let keys: Vec<i64> = sorted
        .as_slice()
        .iter()
        .map(|(key, _)| key.as_int().expect("integer key"))
        .collect();
    assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "flat-map storage is ascending: {keys:?}"
    );
}
