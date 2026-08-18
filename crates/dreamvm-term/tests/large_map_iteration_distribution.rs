//! Ratchet for the large-map enumeration-order defect (L3).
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
//! keys. DREAM sorts every large-map enumeration into ascending term order, so
//! `'$1'` is always last, `KeysAfter` is always exactly `['$1']`, the guard
//! never passes, and the helper doubles forever until it exhausts memory.
//!
//! This is the bounded expression of that non-termination: no OOM, a fixed
//! doubling budget, and a deterministic failure while the order stays sorted.
//! It is `#[ignore]`d because the fix is an open decision, not because the
//! defect is in doubt -- run it with `--ignored` to see it fail. Remove the
//! attribute in the commit that changes the enumeration order.
//!
//! Exact sequence parity with C BEAM is not the bar and is not reachable:
//! `erts_map_hash` routes on `ihash_mix64` over the raw tagged word, so ERTS
//! places atom keys by atom-table index and its own order is VM-run-local.
//! The bar is that all enumeration surfaces agree and that the order is
//! hash-distributed rather than sorted.

use dreamvm_term::{HamtIterationSnapshot, Term};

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
#[ignore = "L3: large-map enumeration is still ascending term order; see the module docs"]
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
