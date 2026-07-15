//! Iteration BIFs: `keys/1`, `values/1`, `iterator/1`, `iterator/2`, `next/1`.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::helpers::{as_map, badarg, badmap};

// ---------------------------------------------------------------------------
// maps:keys/1
// ---------------------------------------------------------------------------

/// `maps:keys/1` -- return all keys of `Map` as a list, in any order.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_keys_1` (line ~210):
/// walks the flatmap key tuple and returns a list. For flatmaps the order
/// is the sorted key order (DREAM's Vec is sorted, so DREAM returns
/// keys in sorted BEAM term order, which is a valid "any order" result).
///
/// Cost is size-proportional (K3 Gap B): OTP `maps_keys_1` runs through the
/// `erts_ycf_trap_driver` with `iterations_per_red = 15` (`erl_map.c:1242`),
/// yielding + charging ~1 reduction per 15 entries. `len(arg1)` counts the
/// map's key-value pairs (the cost DSL sizes both the small and HAMT shapes).
///
/// Perf: builds the cons chain directly off the sorted slice by reverse
/// iteration, skipping the intermediate `Vec<Term>` the earlier
/// `collect()`-then-`vec_to_list` shape paid. Mirrors the lists wave-1
/// borrow-stream discipline: the per-entry work is one clone + one cons cell,
/// with no transient Vec allocation. Iteration order (ascending BEAM term
/// order for small maps, sorted for HAMT) is unchanged.
#[dreamvm_bif_macro::bif(module = "maps", name = "keys", arity = 1, cost = "len(arg1) / 15")]
pub fn maps_keys(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let mut list = Term::nil();
    for (k, _) in pairs.iter().rev() {
        list = Term::cons(k.clone(), list);
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// maps:values/1
// ---------------------------------------------------------------------------

/// `maps:values/1` -- return all values of `Map` as a list, in any order.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP: `erts/emulator/beam/erl_map.c` `maps_values_1` (line ~220):
/// walks the flatmap value array and returns a list. Order follows key order
/// for flatmaps.
///
/// Cost is size-proportional (K3 Gap B): OTP `maps_values_1` runs through the
/// `erts_ycf_trap_driver` with `iterations_per_red = 15` (`erl_map.c:2299`),
/// matching `maps:keys/1`. `len(arg1)` counts the map's key-value pairs.
///
/// Perf: builds the cons chain directly off the sorted slice by reverse
/// iteration, skipping the intermediate `Vec<Term>` the earlier
/// `collect()`-then-`vec_to_list` shape paid (same shape as `keys/1`).
#[dreamvm_bif_macro::bif(module = "maps", name = "values", arity = 1, cost = "len(arg1) / 15")]
pub fn maps_values(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let mut list = Term::nil();
    for (_, v) in pairs.iter().rev() {
        list = Term::cons(v.clone(), list);
    }
    Ok(list)
}

// ---------------------------------------------------------------------------
// maps:iterator/1 -- OTP stdlib, line 1000
// ---------------------------------------------------------------------------

/// `maps:iterator/1` -- create an iterator over `Map`.
///
/// Equivalent to `maps:iterator(Map, undefined)`. Returns `[0 | Map]` --
/// the canonical OTP form for an undefined-order iterator over a flatmap.
/// DREAM's `Repr::Map` is always sorted by key, so undefined-order and
/// ordered-order traversal produce the same sequence in practice.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
///
/// OTP source: `lib/stdlib/src/maps.erl:1000`:
/// `iterator(M) when is_map(M) -> iterator(M, undefined)`.
#[dreamvm_bif_macro::bif(module = "maps", name = "iterator", arity = 1, cost = 2)]
pub fn maps_iterator_1(map: Term) -> Result<Term, Exception> {
    let _ = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    // [0 | Map] -- improper list. Zero is the integer path for erts_internal:map_next.
    Ok(make_iterator(Term::int(0), map))
}

// ---------------------------------------------------------------------------
// maps:iterator/2 -- OTP stdlib, line 1055
// ---------------------------------------------------------------------------

/// `maps:iterator/2` -- create an ordered iterator over `Map`.
///
/// `Order` can be:
/// - `undefined` -- any order (same as `iterator/1`). Returns `[0 | Map]`.
/// - `ordered`   -- ascending BEAM term order. Returns `[Keys | Map]` where
///                  `Keys` is the key list in ascending sorted order.
/// - `reversed`  -- descending BEAM term order. Returns `[RevKeys | Map]`
///                  where `RevKeys` is the key list in reverse sorted order.
/// - `Fun(A, B) -> bool` -- custom ordering. Returns `[SortedKeys | Map]`
///                          where `SortedKeys` is the key list sorted by Fun.
///                          Handled via the HO path in `higher_order.rs`.
///
/// Raises `error:badarg` if `Map` is not a map OR `Order` is invalid. Note
/// this differs from `iterator/1`, which raises `{badmap, Map}`: OTP's
/// `iterator/2` clauses all guard on `is_map(M)`, so a non-map falls through
/// to the final `iterator(M, Order) -> badarg` clause.
///
/// OTP source: `lib/stdlib/src/maps.erl:1057-1075`:
/// ```erlang
/// iterator(M, undefined) when is_map(M) -> [0 | M];
/// iterator(M, ordered)  when is_map(M) -> [lists:sort(maps:keys(M)) | M];
/// iterator(M, reversed) when is_map(M) -> [reverse-sorted keys | M];
/// iterator(M, CmpFun)   when is_map(M), is_function(CmpFun, 2) -> [Keys | M];
/// iterator(M, Order) -> badarg_with_info([M, Order]).
/// ```
///
/// ## DREAM note on `ordered`
///
/// OTP's `ordered` path sorts `maps:keys(M)` via `erts_internal:cmp_term`.
/// DREAM's `Repr::Map` is already maintained in sorted BEAM term order, so
/// the key list is the map's key sequence as-is. The iterator term `[Keys | M]`
/// is **observable from Erlang** (pattern-matchable before `next/1`), so DREAM
/// must materialise the key list -- returning `[0 | M]` would be a visible
/// divergence from OTP.
///
/// ## Fun-comparator path
///
/// When `Order` is a fun, the key list is sorted using it synchronously (via
/// `apply_fun` on the process). This is a higher-order operation living in
/// `higher_order.rs` (`maps_iterator_2_fun_ho`); the interpreter routes Fun
/// Order there. The pure-BIF form here raises `badarg` on `Repr::Fun` because
/// it has no process context to call the comparator.
#[dreamvm_bif_macro::bif(module = "maps", name = "iterator", arity = 2, cost = 3)]
pub fn maps_iterator_2(map: Term, order: Term) -> Result<Term, Exception> {
    // Non-map raises badarg rather than badmap: every OTP iterator/2 clause guards
    // on is_map(M), so a non-map falls to the final badarg clause.
    let pairs = as_map(&map).ok_or_else(badarg)?;

    match order.view() {
        // undefined: any order -- integer path.
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => {
            Ok(make_iterator(Term::int(0), map))
        }
        // ordered: ascending BEAM term order. DREAM's Vec is already sorted,
        // so the key sequence is the keys as-is. Return [Keys | Map].
        // Build the cons chain directly off the slice by reverse iteration
        // (no intermediate Vec), matching `keys/1`.
        ReprView::Atom(a) if a.atom().as_str() == "ordered" => {
            let mut key_list = Term::nil();
            for (k, _) in pairs.iter().rev() {
                key_list = Term::cons(k.clone(), key_list);
            }
            Ok(make_iterator(key_list, map))
        }
        // reversed: descending order -- the key list head is the largest key.
        // Build the cons chain directly: iterate the slice forward, prepending
        // (no intermediate Vec). Forward iteration + prepend yields the same
        // descending order the collect-reverse-then-vec_to_list shape did.
        ReprView::Atom(a) if a.atom().as_str() == "reversed" => {
            let mut key_list = Term::nil();
            for (k, _) in pairs.iter() {
                key_list = Term::cons(k.clone(), key_list);
            }
            Ok(make_iterator(key_list, map))
        }
        // Fun: handled by the HO path; pure-BIF form raises badarg.
        // The interpreter dispatches Fun Order to maps_iterator_2_fun_ho.
        ReprView::Fun(_) => Err(badarg()),
        // Unknown order atom or non-fun/non-atom.
        _ => Err(badarg()),
    }
}

// ---------------------------------------------------------------------------
// maps:next/1 -- OTP stdlib, line 1110
// ---------------------------------------------------------------------------

/// `maps:next/1` -- advance an iterator one step.
///
/// Accepts three iterator forms:
/// - `{K, V, Iter}` -- already a decoded triple: return it directly. This is
///   the form produced by previous `next/1` calls or by `erts_internal:map_next`.
/// - `[Path | Map]` -- an improper list iterator: dispatch to
///   `erts_internal:map_next(Path, Map, iterator)` logic.
/// - `none` -- exhausted iterator: return `none`.
///
/// Raises `error:badarg` for any other argument.
///
/// OTP source: `lib/stdlib/src/maps.erl:1110`:
/// `next({K, V, I}) -> {K, V, I}`.
/// `next([Path | Map]) -> erts_internal:map_next(Path, Map, iterator)`.
/// `next(none) -> none`.
#[dreamvm_bif_macro::bif(module = "maps", name = "next", arity = 1, cost = 2)]
pub fn maps_next(iter: Term) -> Result<Term, Exception> {
    match iter.view() {
        // Already-decoded triple: return as-is.
        ReprView::Tuple(parts) if parts.len() == 3 => Ok(iter.clone()),
        // Improper list [Path | Map] -- dispatch to map_next logic.
        ReprView::Cons(cell_h, cell_t) => {
            let path = cell_h.clone();
            let tail = cell_t;
            // Validate that the tail is a map.
            let _ = as_map(tail).ok_or_else(Exception::badarg_no_interner)?;
            let iterator_mode_term = iterator_atom();
            // Reuse erts_internal::map_next logic: build the iterator chain.
            crate::erts_internal::bif_map_next_inner(path, tail.clone(), iterator_mode_term)
        }
        // Exhausted.
        ReprView::Atom(a) if a.atom().as_str() == "none" => Ok(none_atom()),
        _ => Err(Exception::badarg_no_interner()),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Construct an improper-list iterator term `[Path | Map]`.
///
/// OTP: an iterator is an improper list where the head is the path and the
/// tail is the map. This is the form `maps:iterator/1,2` produce and
/// `maps:next/1` consumes.
///
/// We use `Repr::Cons` with a non-Nil tail (the map term) to form an
/// improper list, matching OTP's `[Path | Map]` encoding.
fn make_iterator(path: Term, map: Term) -> Term {
    Term::cons(path, map)
}

fn none_atom() -> Term {
    Term::atom(Atom::from_utf8(b"none").expect("none is a valid atom"))
}

fn iterator_atom() -> Term {
    static IT: OnceLock<erly_symbols::Atom> = OnceLock::new();
    Term::atom(
        IT.get_or_init(|| Atom::from_utf8(b"iterator").expect("ASCII atom is valid"))
            .clone(),
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn int(n: i64) -> Term {
        Term::int(n)
    }

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn map_of(pairs: Vec<(Term, Term)>) -> Term {
        crate::helpers::make_map_from_unsorted(pairs)
    }

    fn map_from_int_pairs(pairs: Vec<(i64, i64)>) -> Term {
        map_of(pairs.into_iter().map(|(k, v)| (int(k), int(v))).collect())
    }

    // -----------------------------------------------------------------------
    // iterator/1
    // -----------------------------------------------------------------------

    #[test]
    fn iterator_1_returns_improper_list_with_zero_path() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let iter = maps_iterator_1_inner(m.clone()).unwrap();
        // Should be [0 | Map].
        let ReprView::Cons(cell_h, cell_t) = iter.view() else {
            panic!("expected Cons");
        };
        assert_eq!(*cell_h, int(0), "path must be 0");
        assert_eq!(*cell_t, m, "tail must be the map");
    }

    #[test]
    fn iterator_1_raises_badmap_on_non_map() {
        let r = maps_iterator_1_inner(int(42));
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // iterator/2
    // -----------------------------------------------------------------------

    #[test]
    fn iterator_2_undefined_returns_integer_path() {
        let m = map_from_int_pairs(vec![(1, 10)]);
        let r = maps_iterator_2_inner(m.clone(), atom("undefined")).unwrap();
        let ReprView::Cons(cell_h, cell_t) = r.view() else {
            panic!("expected Cons");
        };
        assert_eq!(*cell_h, int(0));
        assert_eq!(*cell_t, m);
    }

    #[test]
    fn iterator_2_ordered_returns_sorted_key_list_path() {
        // OTP: iterator(M, ordered) -> [Keys | M] where Keys is the
        // ascending-sorted key list. The iterator term is observable, so the
        // head must be the key list rather than the integer 0.
        let m = map_from_int_pairs(vec![(2, 20), (1, 10)]);
        let r = maps_iterator_2_inner(m.clone(), atom("ordered")).unwrap();
        let ReprView::Cons(cell_h, cell_t) = r.view() else {
            panic!("expected Cons");
        };
        let keys = crate::helpers::list_to_vec(cell_h).expect("path must be a proper list");
        assert_eq!(keys, vec![int(1), int(2)], "ordered keys must be ascending");
        assert_eq!(*cell_t, m, "tail must be the map");
    }

    #[test]
    fn iterator_2_empty_ordered_returns_nil_key_list() {
        // OTP: maps:iterator(#{}, ordered) -> [[] | #{}].
        let m = map_from_int_pairs(vec![]);
        let r = maps_iterator_2_inner(m.clone(), atom("ordered")).unwrap();
        let ReprView::Cons(cell_h, cell_t) = r.view() else {
            panic!("expected Cons");
        };
        assert!(
            matches!(cell_h.view(), ReprView::Nil),
            "empty map: key list is []"
        );
        assert_eq!(*cell_t, m);
    }

    #[test]
    fn iterator_2_non_map_raises_badarg_not_badmap() {
        // OTP: iterator/2 guards on is_map(M), so a non-map falls to the
        // final badarg clause rather than {badmap, M} (which is iterator/1 only).
        let r = maps_iterator_2_inner(int(42), atom("ordered"));
        assert!(r.is_err());
    }

    #[test]
    fn iterator_2_reversed_returns_reversed_key_list_path() {
        // Map has sorted keys [1, 2, 3]; reversed iterator visits [3, 2, 1].
        let m = map_from_int_pairs(vec![(1, 10), (2, 20), (3, 30)]);
        let r = maps_iterator_2_inner(m.clone(), atom("reversed")).unwrap();
        let ReprView::Cons(cell_h, _cell_t) = r.view() else {
            panic!("expected Cons");
        };
        // Path should be the key list [3, 2, 1].
        let keys = crate::helpers::list_to_vec(cell_h).expect("path must be a proper list");
        assert_eq!(keys, vec![int(3), int(2), int(1)]);
    }

    #[test]
    fn iterator_2_raises_badarg_on_invalid_order() {
        let m = map_from_int_pairs(vec![(1, 10)]);
        let r = maps_iterator_2_inner(m, atom("unknown_order"));
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // next/1
    // -----------------------------------------------------------------------

    #[test]
    fn next_on_none_returns_none() {
        let r = maps_next_inner(atom("none")).unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn next_on_already_decoded_triple_returns_it() {
        let triple = Term::tuple(vec![int(1), int(2), atom("none")]);
        let r = maps_next_inner(triple.clone()).unwrap();
        assert_eq!(r, triple);
    }

    #[test]
    fn next_on_integer_path_iterator_returns_first_entry() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let iter = maps_iterator_1_inner(m).unwrap();
        let r = maps_next_inner(iter).unwrap();
        // Should be {1, 10, {2, 20, none}}.
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple, got {:?}", r);
        };
        assert_eq!(parts[0], int(1));
        assert_eq!(parts[1], int(10));
    }

    #[test]
    fn next_on_reversed_iterator_visits_largest_key_first() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20), (3, 30)]);
        let iter = maps_iterator_2_inner(m, atom("reversed")).unwrap();
        let r = maps_next_inner(iter).unwrap();
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple");
        };
        assert_eq!(parts[0], int(3), "reversed iterator must visit key 3 first");
        assert_eq!(parts[1], int(30));
    }

    #[test]
    fn next_raises_badarg_on_non_iterator() {
        let r = maps_next_inner(int(99));
        assert!(r.is_err());
    }

    #[test]
    fn full_iteration_exhausts_to_none() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let mut iter = maps_iterator_1_inner(m).unwrap();
        let mut keys = vec![];
        loop {
            let stepped = maps_next_inner(iter).unwrap();
            match stepped.view() {
                ReprView::Atom(a) if a.atom().as_str() == "none" => break,
                ReprView::Tuple(parts) => {
                    keys.push(parts[0].clone());
                    iter = parts[2].clone();
                }
                _ => panic!("unexpected shape"),
            }
        }
        assert_eq!(keys, vec![int(1), int(2)]);
    }
}
