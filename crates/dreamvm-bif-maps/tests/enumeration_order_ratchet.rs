//! `maps:keys/1` must report the map's enumeration order, not a sorted one.
//!
//! `crates/dreamvm-term/tests/large_map_iteration_distribution.rs` pins the
//! order the HAMT itself enumerates in. This pins the other half: that the
//! list-returning BIFs serve that same order rather than sorting for
//! themselves. A rewrite that reintroduced a sort in `keys/1` alone would
//! leave the term-crate ratchet green while breaking every caller that depends
//! on the distribution.
//!
//! The caller that depends on it is `ets_SUITE:make_lm_with_dollar/3`
//! (`lib/stdlib/test/ets_SUITE.erl` around line 2180 in OTP-29.0.5), which
//! this file ports through the real `maps:from_keys/2`, `maps:merge/2` and
//! `maps:keys/1` BIF bodies:
//!
//! ```erlang
//! make_lm_with_dollar(Map, LargeMapSize, FlatmapSize) ->
//!     {KeysBefore, KeysAfter} =
//!         lists:splitwith(fun erlang:is_integer/1, maps:keys(Map)),
//!     if length(KeysBefore) =< FlatmapSize;
//!        length(KeysAfter) - 1 =< FlatmapSize ->
//!             NewMap = maps:from_keys(lists:seq(LargeMapSize, LargeMapSize*2), 1),
//!             make_lm_with_dollar(maps:merge(Map, NewMap), LargeMapSize*2, FlatmapSize);
//!        true ->
//!             Map
//!     end.
//! ```
//!
//! The suite states its dependency openly: "We rely on that fact that
//! maps:keys return the keys in iteration order" (:2120). Under an ascending
//! term order the atom `'$1'` is last at every size, `KeysAfter` is
//! permanently `['$1']`, and the real helper doubles until it exhausts
//! memory. On the pinned OTP the same helper terminates at 251 keys; DREAM's
//! own sequence differs (`erts_map_hash` routes on the raw tagged word, so
//! ERTS places atom keys by atom-table index and its order is VM-run-local),
//! which is why this asserts the property and not the sequence.

use dreamvm_bif_maps::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::{ReprView, Term};

/// The suite's non-debug `FlatmapSize`.
const FLATMAP_SIZE: usize = 32;
/// The suite's non-debug starting `LargeMapSize`.
const LARGE_MAP_SIZE: usize = 250;
/// Doublings allowed before the probe reports non-termination instead of
/// reproducing the suite's memory exhaustion.
const DOUBLING_BUDGET: usize = 12;

fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}

fn call(table: &BifTable, function: &str, arity: u32, args: &[Term]) -> Term {
    let bif = table
        .lookup("maps", function, arity)
        .unwrap_or_else(|| panic!("maps:{function}/{arity} is registered"));
    match table.dispatch(bif, args).expect("the probe passes maps") {
        NativeOutcome::Return(term) => term,
        other => panic!("maps:{function}/{arity} returned {other:?}"),
    }
}

fn cons_parts(term: &Term) -> Option<(Term, Term)> {
    match term.view() {
        ReprView::Cons(head, tail) => Some((head.clone(), tail.clone())),
        _ => None,
    }
}

fn list_to_vec(list: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cursor = list.clone();
    while let Some((head, tail)) = cons_parts(&cursor) {
        out.push(head);
        cursor = tail;
    }
    assert!(
        matches!(cursor.view(), ReprView::Nil),
        "a maps BIF returns a proper list"
    );
    out
}

/// `maps:from_keys(lists:seq(From, To), 1)` through the real BIF.
fn from_keys(table: &BifTable, from: usize, to: usize) -> Term {
    let mut list = Term::nil();
    for key in (from..=to).rev() {
        list = Term::cons(
            Term::int(i64::try_from(key).expect("probe key fits i64")),
            list,
        );
    }
    call(table, "from_keys", 2, &[list, Term::int(1)])
}

/// `lists:splitwith(fun erlang:is_integer/1, maps:keys(Map))`, reported as the
/// two lengths the helper's guard tests.
fn split_keys_on_first_non_integer(table: &BifTable, map: &Term) -> (usize, usize) {
    let keys = list_to_vec(&call(table, "keys", 1, std::slice::from_ref(map)));
    let split = keys
        .iter()
        .position(|key| !key.is_integer())
        .expect("the atom key '$1' is always present");
    (split, keys.len() - split - 1)
}

#[test]
fn maps_keys_places_an_atom_key_among_integer_keys() {
    let table = BifTable::new();

    let mut large_map_size = LARGE_MAP_SIZE;
    let mut map = call(
        &table,
        "put",
        3,
        &[atom("$1"), atom("a"), from_keys(&table, 1, large_map_size)],
    );

    for attempt in 0..=DOUBLING_BUDGET {
        let (before, after) = split_keys_on_first_non_integer(&table, &map);
        if before > FLATMAP_SIZE && after > FLATMAP_SIZE {
            return;
        }
        assert!(
            attempt < DOUBLING_BUDGET,
            "maps:keys/1 never placed the atom key '$1' among the integer keys: after \
             {DOUBLING_BUDGET} doublings the split is {before} before / {after} after. \
             ets_SUITE:make_lm_with_dollar/3 doubles until both sides exceed \
             {FLATMAP_SIZE}, so under this order it never terminates."
        );
        let grown = from_keys(&table, large_map_size, large_map_size * 2);
        map = call(&table, "merge", 2, &[map, grown]);
        large_map_size *= 2;
    }
}

/// `maps:keys/1`, `maps:values/1`, and `maps:to_list/1` must agree on one map.
///
/// `maps_SUITE:t_order_consistency` requires it, and the corpus records that
/// case as matching. This is the same invariant at the BIF boundary, so a
/// change that reordered one of the three fails here first.
#[test]
fn keys_values_and_to_list_agree_on_a_large_map() {
    let table = BifTable::new();
    let map = call(
        &table,
        "put",
        3,
        &[atom("$1"), atom("a"), from_keys(&table, 1, LARGE_MAP_SIZE)],
    );

    let keys = list_to_vec(&call(&table, "keys", 1, std::slice::from_ref(&map)));
    let values = list_to_vec(&call(&table, "values", 1, std::slice::from_ref(&map)));
    let pairs = list_to_vec(&call(&table, "to_list", 1, std::slice::from_ref(&map)));

    assert_eq!(keys.len(), LARGE_MAP_SIZE + 1, "every key is reported once");
    assert_eq!(
        values.len(),
        keys.len(),
        "values/1 matches keys/1 in length"
    );
    assert_eq!(
        pairs.len(),
        keys.len(),
        "to_list/1 matches keys/1 in length"
    );

    let zipped: Vec<Term> = keys
        .iter()
        .zip(values.iter())
        .map(|(key, value)| Term::tuple2(key.clone(), value.clone()))
        .collect();
    assert_eq!(
        pairs, zipped,
        "to_list/1 must be the zip of keys/1 and values/1"
    );
}
