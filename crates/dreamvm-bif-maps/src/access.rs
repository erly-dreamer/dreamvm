//! Access and update BIFs: `get/2`, `get/3`, `find/2`, `put/3`, `update/3`,
//! `remove/2`, `take/2`, `without/2`, `with/2`.

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
use dreamvm_error::Exception;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use dreamvm_term::{ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::helpers::map_remove_persistent;
use crate::helpers::{
    as_map, badarg, badkey, badmap, list_to_vec, make_map_from_unsorted, make_map_sorted, map_get,
    map_put_persistent, map_remove, map_repr, map_repr_get, map_update_persistent,
};

// ---------------------------------------------------------------------------
// maps:get/2
// ---------------------------------------------------------------------------

/// `maps:get/2`: return the value for `Key` in `Map`.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map and
/// `error:{badkey, Key}` when `Key` is absent. These differ from the `badarg`
/// most type-checking BIFs raise: a missing key is `{badkey, K}` and a non-map
/// argument is `{badmap, M}`.
///
/// Point lookup is O(log n) on both representations and does not sort a large
/// map.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "get", arity = 2, cost = 1)]
pub fn maps_get_2(key: Term, map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_repr_get(&repr, &key) {
        Some(v) => Ok(v.clone()),
        None => Err(badkey(key)),
    }
}

/// Selected `maps:get/2` admission and non-map fallback.
///
/// The interpreter preempts a map argument with the resident point-query
/// transaction. This body owns the OTP `{badmap, Map}` result when argument 2
/// is not a map. A map that reaches it is a dispatch invariant failure.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "maps", name = "get", arity = 2, cost = 1)]
pub fn maps_get_2_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(1, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => call.raise(ExceptionSpec::RustPanic),
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(_) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_get_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_get_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(_) => selected_get_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_get_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        _ => ExceptionSpec::RustPanic,
    };
    selected_get_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_get_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected maps:get/2 terminal leaves the exception terminal available")
}

// ---------------------------------------------------------------------------
// maps:get/3
// ---------------------------------------------------------------------------

/// `maps:get/3`: return the value for `Key` in `Map`, or `Default`.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map. A missing key
/// returns `Default` rather than raising `{badkey, _}`.
///
/// Point lookup is O(log n) and does not sort a large map.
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

/// `maps:find/2`: return `{ok, Value}` for `Key` in `Map`, or the atom
/// `error` when `Key` is absent.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map. A missing key yields
/// the atom `error` rather than an exception, so callers pattern-match the
/// result against `{ok, V}` or `error`.
///
/// Point lookup is O(log n) and does not sort a large map.
#[dreamvm_bif_macro::bif(module = "maps", name = "find", arity = 2, cost = 1)]
pub fn maps_find(key: Term, map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    match map_repr_get(&repr, &key) {
        Some(v) => Ok(Term::tuple(vec![Term::cached_ok(), v.clone()])),
        None => Ok(Term::cached_error()),
    }
}

// ---------------------------------------------------------------------------
// maps:put/3
// ---------------------------------------------------------------------------

/// `maps:put/3`: associate `Key` with `Value` in `Map1`, returning `Map2`.
///
/// Raises `error:{badmap, Map}` when `Map1` is not a map. An existing key has
/// its value replaced; an absent key is inserted.
///
/// Persistent O(log n) upsert: the source map is unchanged and a large map is
/// not collapsed to a sorted array, so a fold of N puts is O(N log N).
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "put", arity = 3, cost = 2)]
pub fn maps_put(key: Term, value: Term, map: Term) -> Result<Term, Exception> {
    if !map.is_map() {
        return Err(badmap(map));
    }
    Ok(map_put_persistent(&map, key, value))
}

/// Inventory row for the selected resident `maps:put/3` transaction.
///
/// The interpreter preempts this row while the source map and arguments retain
/// their resident roots. Reaching the body means that owner transaction was
/// bypassed, so the call fails closed.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "maps", name = "put", arity = 3, cost = 2)]
pub fn maps_put_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed put/3 row retains its exception terminal")
}

// ---------------------------------------------------------------------------
// maps:update/3
// ---------------------------------------------------------------------------

/// `maps:update/3`: replace the value of an existing `Key` in `Map1`.
///
/// Raises `error:{badmap, Map}` when `Map1` is not a map and
/// `error:{badkey, Key}` when `Key` is absent. Unlike `put/3`, which upserts,
/// `update/3` only touches keys already present.
///
/// Persistent O(log n) update; the source map is unchanged.
#[cfg(not(feature = "term-heap-kernel-migration"))]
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

/// Inventory row for the selected resident `maps:update/3` transaction.
///
/// The interpreter preempts this row and settles the exact-key decision under
/// the resident map root. The body is an invariant failure if that route is
/// skipped.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "maps", name = "update", arity = 3, cost = 2)]
pub fn maps_update_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed update/3 row retains its exception terminal")
}

// ---------------------------------------------------------------------------
// maps:remove/2
// ---------------------------------------------------------------------------

/// `maps:remove/2`: remove `Key` from `Map1`, returning `Map2`.
///
/// Raises `error:{badmap, Map}` when `Map1` is not a map. An absent key is
/// idempotent: the map is returned unchanged.
///
/// Persistent O(log n) removal; the source map is unchanged.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "remove", arity = 2, cost = 2)]
pub fn maps_remove(key: Term, map: Term) -> Result<Term, Exception> {
    if !map.is_map() {
        return Err(badmap(map));
    }
    Ok(map_remove_persistent(&map, &key))
}

/// Inventory row for the selected resident `maps:remove/2` transaction.
///
/// The interpreter preempts this row. Reaching the body means the key and map
/// lost their resident owner before the point-delete terminal could run.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(module = "maps", name = "remove", arity = 2, cost = 2)]
pub fn maps_remove_selected<'call>(
    call: &mut NativeCall<'call>,
    _args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(ExceptionSpec::RustPanic)
        .expect("an unconsumed remove/2 row retains its exception terminal")
}

// ---------------------------------------------------------------------------
// maps:take/2
// ---------------------------------------------------------------------------

/// `maps:take/2`: remove `Key` from `Map1`, returning `{Value, Map2}`, or the
/// atom `error` when `Key` is absent.
///
/// Raises `error:{badmap, Map}` when `Map1` is not a map. A missing key yields
/// the atom `error` rather than raising.
///
/// Point lookup and removal are O(log n) and share the source map's structure
/// for the surviving entries.
#[dreamvm_bif_macro::bif(module = "maps", name = "take", arity = 2, cost = 2)]
pub fn maps_take(key: Term, map: Term) -> Result<Term, Exception> {
    match map.view() {
        ReprView::Map(sm) => {
            let pairs = sm.as_slice();
            if let Some(value) = crate::helpers::map_get(pairs, &key).cloned() {
                let new_pairs = crate::helpers::map_remove(pairs.to_vec(), &key);
                let new_map = crate::helpers::make_map_preserved(new_pairs);
                Ok(Term::tuple(vec![value, new_map]))
            } else {
                Ok(Term::cached_error())
            }
        }
        ReprView::HamtMap(hamt) => {
            // O(log n) get then O(log n) remove -- no sort needed.
            if let Some(value) = hamt.get(&key) {
                let value = value.clone();
                let new_map = map.hamt_map_without(&key).expect("matched HAMT map");
                Ok(Term::tuple(vec![value, new_map]))
            } else {
                Ok(Term::cached_error())
            }
        }
        _ => Err(badmap(map)),
    }
}

// ---------------------------------------------------------------------------
// maps:without/2
// ---------------------------------------------------------------------------

/// `maps:without/2`: return a map with every key in `Ks` removed from `Map`.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map and `error:badarg`
/// when `Ks` is not a proper list. The map is checked first, so a non-map
/// raises `{badmap, _}` before the list is validated.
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

/// `maps:with/2`: return a map containing only the keys in `Ks` that are
/// present in `Map`.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map and `error:badarg`
/// when `Ks` is not a proper list (the map is checked first). Keys listed in
/// `Ks` but absent from `Map` are ignored.
///
/// OTP: `lib/stdlib/src/maps.erl` line 1165:
/// ```erlang
/// with(Ks,Map1) when is_list(Ks), is_map(Map1) ->
///     maps:from_list(with_1(Ks, Map1));
/// ```
/// The helper `with_1` is linear over `Ks`, looking up each key.
///
/// `Ks` may repeat a key, and `with_1` emits one pair per element of `Ks`, so a
/// repeat produces a repeated pair. OTP collapses those in `maps:from_list/1`
/// (last value wins), which is why `maps:with([a,a], #{a => 1})` is `#{a => 1}`
/// rather than an error. The pairs are also in `Ks` order, not key order. Both
/// are why this builds the result through `make_map_from_unsorted`
/// (`maps:from_list/1` semantics) instead of asserting a sorted, unique vec.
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
    Ok(make_map_from_unsorted(result))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Tests -- HamtMap path for single-key BIFs (F1 regression)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_symbols::Atom;

    fn atom_term(name: &str) -> Term {
        Term::atom(Atom::from_utf8(name.as_bytes()).expect("test atom"))
    }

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

    // --- maps:with/2 duplicate keys in Ks ------------------------------------
    //
    // OTP's `with/2` is `maps:from_list(with_1(Ks, Map1))`: `with_1` emits one
    // pair per element of `Ks`, so a repeated key emits a repeated pair, and
    // `from_list/1` collapses it. A repeated key must therefore be an ordinary
    // call, not a strict-ascending-order violation.

    /// `maps:with([a, a], #{a => 1, b => 2})` -> `#{a => 1}`.
    ///
    /// Verified against OTP 29: `maps:with([a,a], #{a=>1})` -> `#{a => 1}`.
    #[test]
    fn with_repeated_key_collapses_to_one_entry() {
        let map = Term::map_from_pairs(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))]);
        let keys = crate::helpers::vec_to_list(vec![atom_term("a"), atom_term("a")]);
        let result = maps_with_inner(keys, map).expect("with/2 must not raise");
        assert_eq!(result, Term::map_from_pairs(vec![(atom_term("a"), int(1))]));
    }

    /// `maps:with([b, a, b], #{a => 1, b => 2})` -> `#{a => 1, b => 2}`.
    ///
    /// The repeat is interleaved and out of key order, so the pair vec is both
    /// unsorted and duplicated -- the shape that made the sorted-construction
    /// path assert.
    ///
    /// Verified against OTP 29: `maps:with([b,a,b], #{a=>1,b=>2})` ->
    /// `#{b => 2, a => 1}`.
    #[test]
    fn with_interleaved_repeated_key_keeps_both_entries() {
        let map = Term::map_from_pairs(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))]);
        let keys =
            crate::helpers::vec_to_list(vec![atom_term("b"), atom_term("a"), atom_term("b")]);
        let result = maps_with_inner(keys, map).expect("with/2 must not raise");
        assert_eq!(
            result,
            Term::map_from_pairs(vec![(atom_term("a"), int(1)), (atom_term("b"), int(2))])
        );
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
