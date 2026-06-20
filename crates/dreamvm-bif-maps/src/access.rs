//! Access and update BIFs: `get/2`, `get/3`, `find/2`, `put/3`, `update/3`,
//! `remove/2`, `take/2`, `without/2`, `with/2`.

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};

use crate::helpers::{
    as_map, badarg, badkey, badmap, list_to_vec, make_map_sorted, map_get, map_put_persistent,
    map_remove, map_remove_persistent, map_repr, map_repr_get, map_update_persistent,
};

// ---------------------------------------------------------------------------
// maps:get/2
// ---------------------------------------------------------------------------

/// `maps:get/2` -- return the value for `Key` in `Map`.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Raises `error:{badkey, Key}` if `Key` is not in the map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_get_2` (line 245):
/// - Not a map: `BIF_P->fvalue = BIF_ARG_2; BIF_ERROR(BIF_P, BADMAP)`.
/// - Key absent: `BIF_P->fvalue = BIF_ARG_1; BIF_ERROR(BIF_P, BADKEY)`.
///
/// Note: unlike most BIFs that raise `badarg` on type errors, `maps:get/2`
/// raises `{badkey, K}` (not `badarg`) when the key is absent and
/// `{badmap, M}` (not `badarg`) when the second arg is not a map. This is
/// a deliberate OTP design; spell it out to prevent "just use badarg" reflex.
///
/// Uses `map_repr` -- O(log n) for both small (binary_search) and large
/// (HAMT get) maps; no sort allocation on the HamtMap path.
#[dreamvm_bif_macro::bif(module = "maps", name = "get", arity = 2, cost = 1)]
pub fn maps_get_2(key: Term, map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_repr_get(&repr, &key) {
        Some(v) => Ok(v.clone()),
        None => Err(badkey(key)),
    }
}

// ---------------------------------------------------------------------------
// maps:get/3
// ---------------------------------------------------------------------------

/// `maps:get/3` -- return the value for `Key` in `Map`, or `Default`.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Never raises `{badkey, _}`; returns `Default` instead.
///
/// OTP: `lib/stdlib/src/maps.erl` line 697:
/// ```erlang
/// get(Key, Map, Default) when is_map(Map) ->
///     case Map of
///         #{Key := Value} -> Value;
///         #{} -> Default
///     end;
/// get(Key, Map, Default) ->
///     error_with_info({badmap,Map}, [Key,Map,Default]).
/// ```
/// Pure Erlang, not a BIF in bif.tab; implemented here for completeness.
///
/// Uses `map_repr` -- O(log n) point lookup; no sort on the HamtMap path.
#[dreamvm_bif_macro::bif(module = "maps", name = "get", arity = 3, cost = 1)]
pub fn maps_get_3(key: Term, map: Term, default: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_repr_get(&repr, &key) {
        Some(v) => Ok(v.clone()),
        None => Ok(default),
    }
}

// ---------------------------------------------------------------------------
// maps:find/2
// ---------------------------------------------------------------------------

/// `maps:find/2` -- return `{ok, Value}` or `error`.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Returns the atom `error` (not an exception) when the key is absent.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_find_2` (line 224):
/// - Is a map: returns `{ok, Value}` or `am_error` (the atom, not BIF_ERROR).
/// - Not a map: `BIF_P->fvalue = BIF_ARG_2; BIF_ERROR(BIF_P, BADMAP)`.
///
/// The return value for a missing key is the atom `error`, not an exception;
/// callers pattern-match the return against `{ok, V}` or `error`.
///
/// Uses `map_repr` -- O(log n) point lookup; no sort on the HamtMap path.
#[dreamvm_bif_macro::bif(module = "maps", name = "find", arity = 2, cost = 1)]
pub fn maps_find(key: Term, map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_repr_get(&repr, &key) {
        Some(v) => {
            let ok_atom = atom_term("ok");
            Ok(Term::tuple(vec![ok_atom, v.clone()]))
        }
        None => Ok(atom_term("error")),
    }
}

// ---------------------------------------------------------------------------
// maps:put/3
// ---------------------------------------------------------------------------

/// `maps:put/3` -- associate `Key` with `Value` in `Map1`, returning `Map2`.
///
/// Raises `error:{badmap, Map}` if `Map1` is not a map.
/// If `Key` already exists, its value is replaced.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_put_3` (line 1898):
/// always succeeds for a valid map; replaces if present, inserts if absent.
///
/// Persistent O(log n) upsert -- no whole-map materialise+sort+rebuild. A fold
/// doing N puts is O(N log N), not O(N^2). See `map_put_persistent`.
#[dreamvm_bif_macro::bif(module = "maps", name = "put", arity = 3, cost = 2)]
pub fn maps_put(key: Term, value: Term, map: Term) -> Result<Term, Exception> {
    if !map.is_map() {
        return Err(badmap(map));
    }
    Ok(map_put_persistent(&map, key, value))
}

// ---------------------------------------------------------------------------
// maps:update/3
// ---------------------------------------------------------------------------

/// `maps:update/3` -- replace value for existing `Key` in `Map1`.
///
/// Raises `error:{badmap, Map}` if `Map1` is not a map.
/// Raises `error:{badkey, Key}` if `Key` is not in the map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_update_3` (line ~1940):
/// - Not a map: BADMAP.
/// - Key absent: `BIF_P->fvalue = BIF_ARG_1; BIF_ERROR(BIF_P, BADKEY)`.
///
/// Note: unlike `put/3` which upserts, `update/3` only updates existing keys.
/// This distinction matters for OTP gen_server pattern-matched state updates.
///
/// Persistent O(log n) update -- no whole-map materialise+sort+rebuild. See
/// `map_update_persistent`.
#[dreamvm_bif_macro::bif(module = "maps", name = "update", arity = 3, cost = 2)]
pub fn maps_update(key: Term, value: Term, map: Term) -> Result<Term, Exception> {
    if !map.is_map() {
        return Err(badmap(map));
    }
    match map_update_persistent(&map, &key, value) {
        Some(updated) => Ok(updated),
        None => Err(badkey(key)),
    }
}

// ---------------------------------------------------------------------------
// maps:remove/2
// ---------------------------------------------------------------------------

/// `maps:remove/2` -- remove `Key` from `Map1`, returning `Map2`.
///
/// Raises `error:{badmap, Map}` if `Map1` is not a map.
/// If `Key` is not in the map, returns the map unchanged.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_remove_2` (line ~1960):
/// idempotent; absent key returns the original map.
///
/// Persistent O(log n) removal -- no whole-map materialise+sort+rebuild. See
/// `map_remove_persistent`.
#[dreamvm_bif_macro::bif(module = "maps", name = "remove", arity = 2, cost = 2)]
pub fn maps_remove(key: Term, map: Term) -> Result<Term, Exception> {
    if !map.is_map() {
        return Err(badmap(map));
    }
    Ok(map_remove_persistent(&map, &key))
}

// ---------------------------------------------------------------------------
// maps:take/2
// ---------------------------------------------------------------------------

/// `maps:take/2` -- remove `Key` from `Map1`, returning `{Value, Map2}` or `error`.
///
/// Raises `error:{badmap, Map}` if `Map1` is not a map.
/// Returns the atom `error` (not an exception) when the key is absent.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_take_2` (line ~1980):
/// - Is a map, key present: returns `{Value, NewMap}`.
/// - Is a map, key absent: returns `am_error` (atom, not BIF_ERROR).
/// - Not a map: `BIF_P->fvalue = BIF_ARG_2; BIF_ERROR(BIF_P, BADMAP)`.
///
/// Uses `map_repr` for the key lookup -- O(log n) for both representations.
/// The HamtMap removal path clones + removes via `imbl::HashMap::without`,
/// O(log n), and wraps the result with `hamt_map_offheap` (no whole-map
/// re-off-heap: `without` only shares the source's already-off-heap interiors).
#[dreamvm_bif_macro::bif(module = "maps", name = "take", arity = 2, cost = 2)]
pub fn maps_take(key: Term, map: Term) -> Result<Term, Exception> {
    match map.view() {
        ReprView::Map(sm) => {
            let pairs = sm.as_slice();
            if let Ok(idx) = pairs.binary_search_by(|(k, _)| k.cmp(&key)) {
                let value = pairs[idx].1.clone();
                let mut new_pairs = pairs.to_vec();
                new_pairs.remove(idx);
                let new_map = make_map_sorted(new_pairs);
                Ok(Term::tuple(vec![value, new_map]))
            } else {
                Ok(atom_term("error"))
            }
        }
        ReprView::HamtMap(hamt) => {
            // O(log n) get then O(log n) remove -- no sort needed.
            if let Some(value) = hamt.get(&key) {
                let value = value.clone();
                let new_hamt = hamt.without(&key);
                Ok(Term::tuple(vec![value, Term::hamt_map_offheap(new_hamt)]))
            } else {
                Ok(atom_term("error"))
            }
        }
        _ => Err(badmap(map)),
    }
}

// ---------------------------------------------------------------------------
// maps:without/2
// ---------------------------------------------------------------------------

/// `maps:without/2` -- return a map with all keys in `Ks` removed.
///
/// Raises `error:badarg` if `Ks` is not a proper list or `Map` is not a map.
///
/// OTP: `lib/stdlib/src/maps.erl` line 1139:
/// ```erlang
/// without(Ks, M) when is_list(Ks), is_map(M) ->
///     lists:foldl(fun maps:remove/2, M, Ks);
/// without(Ks, M) ->
///     error_with_info(error_type(M), [Ks,M]).
/// ```
/// Pure Erlang; implemented here without higher-order `foldl`.
#[dreamvm_bif_macro::bif(module = "maps", name = "without", arity = 2, cost = 2)]
pub fn maps_without(keys_list: Term, map: Term) -> Result<Term, Exception> {
    // Check map type first (matches OTP's error priority: badmap before badarg).
    let pairs = match as_map(&map) {
        Some(p) => p,
        None => return Err(badmap(map)),
    };
    let keys = list_to_vec(&keys_list).ok_or_else(badarg)?;
    let mut current = pairs.into_owned();
    for k in &keys {
        current = map_remove(current, k);
    }
    Ok(make_map_sorted(current))
}

// ---------------------------------------------------------------------------
// maps:with/2
// ---------------------------------------------------------------------------

/// `maps:with/2` -- return a map containing only the keys in `Ks`.
///
/// Raises `error:badarg` if `Ks` is not a proper list or `Map` is not a map.
/// Keys in `Ks` that are absent from `Map` are silently ignored.
///
/// OTP: `lib/stdlib/src/maps.erl` line 1165:
/// ```erlang
/// with(Ks,Map1) when is_list(Ks), is_map(Map1) ->
///     maps:from_list(with_1(Ks, Map1));
/// ```
/// The helper `with_1` is linear over `Ks`, looking up each key.
#[dreamvm_bif_macro::bif(module = "maps", name = "with", arity = 2, cost = 2)]
pub fn maps_with(keys_list: Term, map: Term) -> Result<Term, Exception> {
    let pairs = match as_map(&map) {
        Some(p) => p,
        None => return Err(badmap(map)),
    };
    let keys = list_to_vec(&keys_list).ok_or_else(badarg)?;
    let mut result: Vec<(Term, Term)> = Vec::with_capacity(keys.len());
    for k in keys {
        if let Some(v) = map_get(&pairs, &k) {
            result.push((k, v.clone()));
        }
    }
    // result may not be sorted (keys came in list order). Sort it.
    result.sort_by(|(ka, _), (kb, _)| ka.cmp(kb));
    Ok(make_map_sorted(result))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Construct an atom Term from a static ASCII name using a OnceLock cache.
pub(crate) fn atom_term(name: &'static str) -> Term {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::OnceLock;
    // Use a global map of static-str -> cached atom rather than per-site
    // OnceLock, since the number of atom names is small and fixed.
    static CACHE: OnceLock<Mutex<HashMap<&'static str, erly_symbols::Atom>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let atom = {
        let mut guard = cache.lock().expect("atom cache lock");
        guard
            .entry(name)
            .or_insert_with(|| {
                erly_symbols::Atom::from_utf8(name.as_bytes()).expect("ASCII atom is valid")
            })
            .clone()
    };
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Tests -- HamtMap path for single-key BIFs (F1 regression)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a 50-entry map that is guaranteed to be a HamtMap (>32 entries).
    /// Entries: `(i, i*10)` for `i` in `0..50`.
    fn large_hamt() -> Term {
        let pairs: Vec<(Term, Term)> = (0i64..50)
            .map(|i| (Term::from(i), Term::from(i * 10)))
            .collect();
        Term::map_from_pairs(pairs)
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    // --- maps:get/2 on HamtMap -----------------------------------------------

    /// `get/2` on a 50-entry HamtMap returns the correct value via O(log n)
    /// HAMT lookup -- no full-map sort.  Regression test for F1.
    #[test]
    fn get_2_hamt_present_key() {
        let m = large_hamt();
        assert!(matches!(m.view(), ReprView::HamtMap(_)), "must be HamtMap");
        let result = maps_get_2_inner(int(7), m).expect("key 7 must be present");
        assert_eq!(result, int(70));
    }

    #[test]
    fn get_2_hamt_absent_key_raises_badkey() {
        let m = large_hamt();
        let err = maps_get_2_inner(int(999), m).expect_err("absent key must raise badkey");
        // Exception payload is `{badkey, 999}` -- check it's an error.
        assert!(
            matches!(err, dreamvm_error::Exception { .. }),
            "must be an Exception"
        );
    }

    #[test]
    fn get_2_hamt_non_map_raises_badmap() {
        let err = maps_get_2_inner(int(1), int(42)).expect_err("non-map must raise badmap");
        assert!(matches!(err, dreamvm_error::Exception { .. }));
    }

    // --- maps:get/3 on HamtMap -----------------------------------------------

    #[test]
    fn get_3_hamt_present_key() {
        let m = large_hamt();
        let result = maps_get_3_inner(int(15), m, int(-1)).expect("key 15 must be present");
        assert_eq!(result, int(150));
    }

    #[test]
    fn get_3_hamt_absent_key_returns_default() {
        let m = large_hamt();
        let result =
            maps_get_3_inner(int(999), m, int(-1)).expect("absent key must return default");
        assert_eq!(result, int(-1));
    }

    // --- maps:find/2 on HamtMap ----------------------------------------------

    #[test]
    fn find_hamt_present_key_returns_ok_tuple() {
        let m = large_hamt();
        let result = maps_find_inner(int(3), m).expect("find must succeed");
        // Should be {ok, 30}.
        let ReprView::Tuple(parts) = result.view() else {
            panic!("expected {{ok, V}} tuple, got {:?}", result);
        };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[1], int(30));
    }

    #[test]
    fn find_hamt_absent_key_returns_error_atom() {
        let m = large_hamt();
        let result = maps_find_inner(int(999), m).expect("find must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
            "absent key must return the atom `error`, got {:?}",
            result
        );
    }

    // --- maps:take/2 on HamtMap ----------------------------------------------

    #[test]
    fn take_hamt_present_key_returns_value_and_smaller_map() {
        let m = large_hamt();
        let result = maps_take_inner(int(5), m).expect("take must succeed");
        // Should be {50, Map2} where Map2 has 49 entries.
        let ReprView::Tuple(parts) = result.view() else {
            panic!("expected {{Value, Map}} tuple, got {:?}", result);
        };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], int(50));
        // Result map must not contain key 5.
        let remaining = &parts[1];
        assert!(
            matches!(remaining.view(), ReprView::HamtMap(_)),
            "must remain a HamtMap"
        );
        if let ReprView::HamtMap(h) = remaining.view() {
            assert_eq!(h.len(), 49);
            assert!(h.get(&int(5)).is_none(), "key 5 must be gone");
            // Other entries intact.
            assert_eq!(h.get(&int(6)), Some(&int(60)));
        }
    }

    #[test]
    fn take_hamt_absent_key_returns_error_atom() {
        let m = large_hamt();
        let result = maps_take_inner(int(999), m).expect("take must not raise on absent key");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "error"),
            "absent key must return the atom `error`"
        );
    }

    // --- persistent put/update/remove: flatmap + hashmap semantics -----------
    //
    // These pin the put/update/remove rewrite (whole-map sort+rebuild ->
    // persistent O(log n) insert): the result map must be byte-identical to the
    // pre-rewrite whole-map path for an existing key, a new key, and a missing
    // key, on BOTH the small (sorted-Vec) and large (HamtMap) representation.

    fn small_map(pairs: &[(i64, i64)]) -> Term {
        Term::map_from_pairs(
            pairs
                .iter()
                .map(|&(k, v)| (Term::from(k), Term::from(v)))
                .collect(),
        )
    }

    /// Reference upsert via the OTP-faithful whole-map path -- the oracle the
    /// persistent path must agree with.
    fn ref_put(map: &Term, key: Term, value: Term) -> Term {
        let pairs = crate::helpers::as_map(map).unwrap().into_owned();
        crate::helpers::make_map_sorted(crate::helpers::map_put(pairs, key, value))
    }

    #[test]
    fn put_flatmap_existing_new_and_value_identity() {
        let m = small_map(&[(1, 10), (2, 20), (3, 30)]);
        // Existing key overwrites.
        let r = maps_put_inner(int(2), int(222), m.clone()).unwrap();
        assert_eq!(r, ref_put(&m, int(2), int(222)));
        assert!(matches!(r.view(), ReprView::Map(_)), "stays a flatmap");
        // New key inserts.
        let r = maps_put_inner(int(9), int(90), m.clone()).unwrap();
        assert_eq!(r, ref_put(&m, int(9), int(90)));
        // Source map is untouched (persistence).
        assert_eq!(m, small_map(&[(1, 10), (2, 20), (3, 30)]));
    }

    #[test]
    fn put_hashmap_existing_and_new_key_match_whole_map_path() {
        let m = large_hamt(); // 0..50 -> i*10
        assert!(matches!(m.view(), ReprView::HamtMap(_)));
        // Existing key (7 -> 70) overwrites to 777.
        let r = maps_put_inner(int(7), int(777), m.clone()).unwrap();
        assert_eq!(r, ref_put(&m, int(7), int(777)));
        assert!(matches!(r.view(), ReprView::HamtMap(_)), "stays a hashmap");
        if let ReprView::HamtMap(h) = r.view() {
            assert_eq!(h.get(&int(7)), Some(&int(777)));
            assert_eq!(h.get(&int(8)), Some(&int(80)), "other keys preserved");
            assert_eq!(h.len(), 50, "overwrite keeps size");
        }
        // New key (999) inserts.
        let r = maps_put_inner(int(999), int(1), m.clone()).unwrap();
        assert_eq!(r, ref_put(&m, int(999), int(1)));
        if let ReprView::HamtMap(h) = r.view() {
            assert_eq!(h.len(), 51, "new key grows the map");
        }
        // Source untouched.
        assert!(matches!(m.view(), ReprView::HamtMap(h) if h.len() == 50));
    }

    #[test]
    fn put_non_map_raises_badmap() {
        assert!(maps_put_inner(int(1), int(2), int(42)).is_err());
    }

    #[test]
    fn update_existing_key_flatmap_and_hashmap() {
        let sm = small_map(&[(1, 10), (2, 20)]);
        let r = maps_update_inner(int(1), int(11), sm.clone()).unwrap();
        assert_eq!(r, small_map(&[(1, 11), (2, 20)]));

        let hm = large_hamt();
        let r = maps_update_inner(int(5), int(55), hm.clone()).unwrap();
        if let ReprView::HamtMap(h) = r.view() {
            assert_eq!(h.get(&int(5)), Some(&int(55)));
            assert_eq!(h.len(), 50);
        } else {
            panic!("must stay a hashmap");
        }
    }

    #[test]
    fn update_missing_key_raises_badkey_both_reps() {
        let sm = small_map(&[(1, 10)]);
        assert!(maps_update_inner(int(99), int(0), sm).is_err());
        let hm = large_hamt();
        assert!(maps_update_inner(int(999), int(0), hm).is_err());
    }

    #[test]
    fn remove_present_absent_flatmap_and_hashmap() {
        // Flatmap: present key removed, absent key is a no-op.
        let sm = small_map(&[(1, 10), (2, 20), (3, 30)]);
        assert_eq!(
            maps_remove_inner(int(2), sm.clone()).unwrap(),
            small_map(&[(1, 10), (3, 30)])
        );
        assert_eq!(maps_remove_inner(int(99), sm.clone()).unwrap(), sm);

        // Hashmap: present key removed (size shrinks), absent key is a no-op.
        let hm = large_hamt();
        let r = maps_remove_inner(int(10), hm.clone()).unwrap();
        if let ReprView::HamtMap(h) = r.view() {
            assert_eq!(h.len(), 49);
            assert!(h.get(&int(10)).is_none());
            assert_eq!(h.get(&int(11)), Some(&int(110)), "neighbours intact");
        } else {
            panic!("must stay a hashmap");
        }
        // Absent key: content-equal to the original.
        assert_eq!(maps_remove_inner(int(999), hm.clone()).unwrap(), hm);
    }

    // --- perf-shaped: a fold of N puts must be ~O(N log N), not O(N^2) -------
    //
    // Before the rewrite each `maps:put` collapsed the HAMT to a sorted Vec and
    // rebuilt it (O(n) per put -> O(N^2) for the fold). With the persistent
    // insert each put is O(log n). 50k puts on a hashmap accumulator completes
    // in well under a second; the old path took multiple seconds. The wall-clock
    // bound is deliberately loose (seconds, not milliseconds) so the assertion
    // is robust across machines/CI while still catching a return to quadratic.
    #[test]
    fn put_fold_50k_is_subquadratic() {
        use std::time::Instant;
        // Seed a hashmap so the accumulator stays a HamtMap throughout.
        let mut acc = large_hamt(); // 50 entries
        let n = 50_000i64;
        let start = Instant::now();
        for i in 100..(100 + n) {
            acc = maps_put_inner(int(i), int(i * 2), acc).expect("put must succeed");
        }
        let elapsed = start.elapsed();
        // Sanity: every key landed.
        if let ReprView::HamtMap(h) = acc.view() {
            assert_eq!(h.len() as i64, 50 + n);
            assert_eq!(h.get(&int(100)), Some(&int(200)));
            assert_eq!(h.get(&int(100 + n - 1)), Some(&int((100 + n - 1) * 2)));
        } else {
            panic!("accumulator must remain a hashmap");
        }
        assert!(
            elapsed.as_secs() < 5,
            "50k-put fold took {:?}; a return to O(N^2) whole-map rebuild would \
             blow well past this loose bound",
            elapsed
        );
    }
}
