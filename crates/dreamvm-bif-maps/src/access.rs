//! Access and update BIFs: `get/2`, `get/3`, `find/2`, `put/3`, `update/3`,
//! `remove/2`, `take/2`, `without/2`, `with/2`.

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::helpers::{
    as_map, badarg, badkey, badmap, list_to_vec, make_map_sorted, map_get, map_put, map_remove,
    map_repr, map_repr_get, map_update,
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
            Ok(Term(Repr::Tuple(Box::new(vec![ok_atom, v.clone()]))))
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
#[dreamvm_bif_macro::bif(module = "maps", name = "put", arity = 3, cost = 2)]
pub fn maps_put(key: Term, value: Term, map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    Ok(make_map_sorted(map_put(pairs.into_owned(), key, value)))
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
#[dreamvm_bif_macro::bif(module = "maps", name = "update", arity = 3, cost = 2)]
pub fn maps_update(key: Term, value: Term, map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_update(pairs.into_owned(), &key, value) {
        Some(updated) => Ok(make_map_sorted(updated)),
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
#[dreamvm_bif_macro::bif(module = "maps", name = "remove", arity = 2, cost = 2)]
pub fn maps_remove(key: Term, map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    Ok(make_map_sorted(map_remove(pairs.into_owned(), &key)))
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
/// O(log n), and rebuilds the `Repr::HamtMap` without a sort.
#[dreamvm_bif_macro::bif(module = "maps", name = "take", arity = 2, cost = 2)]
pub fn maps_take(key: Term, map: Term) -> Result<Term, Exception> {
    match &map.0 {
        Repr::Map(sm) => {
            let pairs = sm.as_slice();
            if let Ok(idx) = pairs.binary_search_by(|(k, _)| k.cmp(&key)) {
                let value = pairs[idx].1.clone();
                let mut new_pairs = pairs.to_vec();
                new_pairs.remove(idx);
                let new_map = make_map_sorted(new_pairs);
                Ok(Term(Repr::Tuple(Box::new(vec![value, new_map]))))
            } else {
                Ok(atom_term("error"))
            }
        }
        Repr::HamtMap(hamt) => {
            // O(log n) get then O(log n) remove -- no sort needed.
            if let Some(value) = hamt.get(&key) {
                let value = value.clone();
                let new_hamt = hamt.without(&key);
                Ok(Term(Repr::Tuple(Box::new(vec![
                    value,
                    Term(Repr::HamtMap(Box::new(new_hamt))),
                ]))))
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
    use dreamvm_term::Repr;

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
        assert!(matches!(m.0, Repr::HamtMap(_)), "must be HamtMap");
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
        let Repr::Tuple(parts) = &result.0 else {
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
            matches!(&result.0, Repr::Atom(a) if a.atom().as_str() == "error"),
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
        let Repr::Tuple(parts) = &result.0 else {
            panic!("expected {{Value, Map}} tuple, got {:?}", result);
        };
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0], int(50));
        // Result map must not contain key 5.
        let remaining = &parts[1];
        assert!(
            matches!(remaining.0, Repr::HamtMap(_)),
            "must remain a HamtMap"
        );
        if let Repr::HamtMap(h) = &remaining.0 {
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
            matches!(&result.0, Repr::Atom(a) if a.atom().as_str() == "error"),
            "absent key must return the atom `error`"
        );
    }
}
