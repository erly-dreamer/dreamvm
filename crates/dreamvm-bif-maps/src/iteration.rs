//! Iteration BIFs: `keys/1`, `values/1`, `iterator/1`, `iterator/2`, `next/1`.

use std::sync::OnceLock;

use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

use crate::helpers::{as_map, badarg, badmap, vec_to_list};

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
#[dreamvm_bif_macro::bif(module = "maps", name = "keys", arity = 1, cost = 2)]
pub fn maps_keys(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
    Ok(vec_to_list(keys))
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
#[dreamvm_bif_macro::bif(module = "maps", name = "values", arity = 1, cost = 2)]
pub fn maps_values(map: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;
    let values: Vec<Term> = pairs.iter().map(|(_, v)| v.clone()).collect();
    Ok(vec_to_list(values))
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
    Ok(make_iterator(Term(Repr::Int(0)), map))
}

// ---------------------------------------------------------------------------
// maps:iterator/2 -- OTP stdlib, line 1055
// ---------------------------------------------------------------------------

/// `maps:iterator/2` -- create an ordered iterator over `Map`.
///
/// `Order` can be:
/// - `undefined` -- any order (same as `iterator/1`). Returns `[0 | Map]`.
/// - `ordered`   -- ascending BEAM term order. DREAM's map is already sorted,
///                  so returns `[0 | Map]` (same as `undefined`).
/// - `reversed`  -- descending BEAM term order. Returns `[RevKeys | Map]`
///                  where `RevKeys` is the key list in reverse sorted order.
/// - `Fun(A, B) -> bool` -- custom ordering. Returns `[SortedKeys | Map]`
///                          where `SortedKeys` is the key list sorted by Fun.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Raises `error:badarg` if `Order` is invalid.
///
/// OTP source: `lib/stdlib/src/maps.erl:1055`:
/// `iterator(M, undefined) when is_map(M) -> [0 | M]`.
/// `iterator(M, ordered) when is_map(M) -> [Keys | M]` (sorted keys).
/// etc.
///
/// ## DREAM note on `ordered`
///
/// OTP's `ordered` path calls `erts_internal:cmp_term(A, B) =< 0` via
/// `lists:sort(CmpFun, maps:keys(M))`. DREAM's `Repr::Map` is maintained
/// in sorted BEAM term order, so `ordered` == `undefined` == integer-path
/// iterator. Returning `[0 | Map]` is semantically correct.
///
/// ## Fun-comparator path
///
/// When `Order` is a fun, we sort the key list using it synchronously (via
/// `apply_fun` on the process). This means `iterator/2` with a fun is a
/// higher-order operation -- it lives in `higher_order.rs` as a separate
/// `maps_iterator_2_with_fun_ho` helper. The pure-BIF form here handles
/// `undefined`, `ordered`, and `reversed` only. The interpreter dispatch
/// must check if Order is a fun and route accordingly.
///
/// For the pure-BIF form (non-fun Order), this BIF covers `undefined`,
/// `ordered`, and `reversed`. Fun-Order is handled in `higher_order.rs`.
#[dreamvm_bif_macro::bif(module = "maps", name = "iterator", arity = 2, cost = 3)]
pub fn maps_iterator_2(map: Term, order: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(|| badmap(map.clone()))?;

    match &order.0 {
        // undefined: any order -- integer path
        Repr::Atom(a) if a.atom().as_str() == "undefined" => {
            Ok(make_iterator(Term(Repr::Int(0)), map))
        }
        // ordered: ascending BEAM term order -- DREAM map is already sorted
        Repr::Atom(a) if a.atom().as_str() == "ordered" => {
            Ok(make_iterator(Term(Repr::Int(0)), map))
        }
        // reversed: descending order -- reverse the key list
        Repr::Atom(a) if a.atom().as_str() == "reversed" => {
            let rev_keys: Vec<Term> = pairs.iter().rev().map(|(k, _)| k.clone()).collect();
            let key_list = vec_to_list(rev_keys);
            Ok(make_iterator(key_list, map))
        }
        // Fun: handled by HO path; pure-BIF form raises badarg.
        // The interpreter dispatches to maps_iterator_2_with_fun_ho for Fun terms.
        Repr::Fun(_) => {
            // This arm is reached only when the dispatcher sends here instead of
            // the HO path (e.g. unit tests calling the inner function directly).
            // Return badarg -- the real flow goes through HoBifTable.
            Err(badarg())
        }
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
    match &iter.0 {
        // Already-decoded triple: return as-is.
        Repr::Tuple(parts) if parts.len() == 3 => Ok(iter.clone()),
        // Improper list [Path | Map] -- dispatch to map_next logic.
        Repr::Cons(cell) => {
            let path = cell.0.clone();
            let tail = &cell.1;
            // Validate that the tail is a map.
            let _ = as_map(tail).ok_or_else(Exception::badarg_no_interner)?;
            let iterator_mode_term = iterator_atom();
            // Reuse erts_internal::map_next logic: build the iterator chain.
            crate::erts_internal::bif_map_next_inner(path, tail.clone(), iterator_mode_term)
        }
        // Exhausted.
        Repr::Atom(a) if a.atom().as_str() == "none" => Ok(none_atom()),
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
    Term(Repr::Cons(Box::new((path, map))))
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
    use dreamvm_term::Repr;

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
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
        let Repr::Cons(cell) = &iter.0 else {
            panic!("expected Cons");
        };
        assert_eq!(cell.0, int(0), "path must be 0");
        assert_eq!(cell.1, m, "tail must be the map");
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
        let Repr::Cons(cell) = &r.0 else {
            panic!("expected Cons");
        };
        assert_eq!(cell.0, int(0));
        assert_eq!(cell.1, m);
    }

    #[test]
    fn iterator_2_ordered_returns_integer_path() {
        // DREAM map is already sorted; ordered == undefined in DREAM.
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let r = maps_iterator_2_inner(m.clone(), atom("ordered")).unwrap();
        let Repr::Cons(cell) = &r.0 else {
            panic!("expected Cons");
        };
        assert_eq!(cell.0, int(0));
    }

    #[test]
    fn iterator_2_reversed_returns_reversed_key_list_path() {
        // Map has sorted keys [1, 2, 3]; reversed iterator visits [3, 2, 1].
        let m = map_from_int_pairs(vec![(1, 10), (2, 20), (3, 30)]);
        let r = maps_iterator_2_inner(m.clone(), atom("reversed")).unwrap();
        let Repr::Cons(cell) = &r.0 else {
            panic!("expected Cons");
        };
        // Path should be the key list [3, 2, 1].
        let keys = crate::helpers::list_to_vec(&cell.0).expect("path must be a proper list");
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
        assert!(matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn next_on_already_decoded_triple_returns_it() {
        let triple = Term(Repr::Tuple(vec![int(1), int(2), atom("none")]));
        let r = maps_next_inner(triple.clone()).unwrap();
        assert_eq!(r, triple);
    }

    #[test]
    fn next_on_integer_path_iterator_returns_first_entry() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let iter = maps_iterator_1_inner(m).unwrap();
        let r = maps_next_inner(iter).unwrap();
        // Should be {1, 10, {2, 20, none}}.
        let Repr::Tuple(parts) = &r.0 else {
            panic!("expected 3-tuple, got {:?}", r.0);
        };
        assert_eq!(parts[0], int(1));
        assert_eq!(parts[1], int(10));
    }

    #[test]
    fn next_on_reversed_iterator_visits_largest_key_first() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20), (3, 30)]);
        let iter = maps_iterator_2_inner(m, atom("reversed")).unwrap();
        let r = maps_next_inner(iter).unwrap();
        let Repr::Tuple(parts) = &r.0 else {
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
            match &stepped.0 {
                Repr::Atom(a) if a.atom().as_str() == "none" => break,
                Repr::Tuple(parts) => {
                    keys.push(parts[0].clone());
                    iter = parts[2].clone();
                }
                _ => panic!("unexpected shape"),
            }
        }
        assert_eq!(keys, vec![int(1), int(2)]);
    }
}
