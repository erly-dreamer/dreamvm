//! Construction and sizing BIFs: `new/0`, `from_list/1`, `to_list/1`,
//! `from_keys/2`, `size/1`, `is_key/2`.

use dreamvm_error::Exception;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_error::{NativeOutcome, YieldingBifStep};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::{NativeOutcome, YieldingMapSnapshotRole};
use dreamvm_term::{ReprView, Term};

use crate::helpers::{
    badarg, badmap, list_to_vec, make_map_from_unsorted, make_map_sorted, map_repr,
    map_repr_contains, map_repr_len,
};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::helpers::{enumeration_pairs, vec_to_list};

// ---------------------------------------------------------------------------
// maps:new/0
// ---------------------------------------------------------------------------

/// `maps:new/0`: return an empty map.
///
/// Never raises.
#[dreamvm_bif_macro::bif(module = "maps", name = "new", arity = 0, cost = 1)]
pub fn maps_new() -> Result<Term, Exception> {
    Ok(make_map_sorted(Vec::new()))
}

// ---------------------------------------------------------------------------
// maps:from_list/1
// ---------------------------------------------------------------------------

/// `maps:from_list/1`: build a map from a list of `{Key, Value}` tuples.
///
/// Raises `error:badarg` when the argument is not a proper list of 2-tuples.
/// When the same key appears more than once, the last (rightmost) value wins.
///
/// Cost is proportional to the input list length.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "from_list",
    arity = 1,
    cost = "len(arg1) / 40"
)]
pub fn maps_from_list(list: Term) -> Result<Term, Exception> {
    let items = list_to_vec(&list).ok_or_else(badarg)?;
    let mut pairs = Vec::with_capacity(items.len());
    for item in items {
        match item.view() {
            ReprView::Tuple(elems) if elems.len() == 2 => {
                pairs.push((elems[0].clone(), elems[1].clone()));
            }
            _ => return Err(badarg()),
        }
    }
    Ok(make_map_from_unsorted(pairs))
}

// ---------------------------------------------------------------------------
// maps:to_list/1
// ---------------------------------------------------------------------------

/// `maps:to_list/1`: return the map's key-value pairs as a list of
/// `{Key, Value}` tuples.
///
/// Accepts a map or a `maps:iterator/1,2` iterator and returns every pair.
/// Large maps have no default-order guarantee, so use an `ordered` iterator
/// when order is part of the result. The pairs come out in the same
/// enumeration order `keys/1`, `values/1`, and the iterator use.
///
/// Raises `error:{badmap, MapOrIterator}` when the argument is neither a map
/// nor a valid iterator.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "to_list", arity = 1, cost = 2)]
pub fn maps_to_list(map: Term) -> Result<Term, Exception> {
    // Fast path: a direct map term.
    if let Some(pairs) = enumeration_pairs(&map) {
        // Build the cons chain directly off the enumeration slice by reverse
        // iteration, skipping the intermediate `Vec<Term>` of tuples the
        // earlier `collect()`-then-`vec_to_list` shape paid. Mirrors the
        // lists wave-1 borrow-stream discipline: per-entry work is one tuple
        // + one cons cell, no transient Vec. Pair order is unchanged.
        let mut list = Term::nil();
        for (k, v) in pairs.iter().rev() {
            list = Term::cons(Term::tuple2(k.clone(), v.clone()), list);
        }
        return Ok(list);
    }
    // Iterator path: walk via maps:next/1. Any error becomes {badmap, Iter}.
    to_list_from_iterator(&map).map_err(|_| badmap(map.clone()))
}

/// Selected direct-map form of `maps:to_list/1`.
///
/// Iterator inputs remain behind the separate typed `map_next` boundary. A
/// direct map yields to the resident Store snapshot transaction and retains no
/// pair, chunk, Store, or execution word in its continuation.
#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "to_list",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_to_list(map: Term) -> Result<NativeOutcome, Exception> {
    map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    Ok(crate::snapshot::start_map_snapshot(
        YieldingMapSnapshotRole::Association,
    ))
}

/// Drain an iterator into a list of `{K, V}` tuples by repeatedly calling
/// `maps:next/1`, mirroring OTP's `to_list_from_iterator/1`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn to_list_from_iterator(iter: &Term) -> Result<Term, Exception> {
    let mut tuples: Vec<Term> = Vec::new();
    let mut cur = iter.clone();
    loop {
        let stepped = complete_native_outcome(crate::iteration::maps_next_inner(cur)?)?;
        match stepped.view() {
            // {K, V, NextIter}: collect the pair, continue.
            ReprView::Tuple(parts) if parts.len() == 3 => {
                tuples.push(Term::tuple2(parts[0].clone(), parts[1].clone()));
                cur = parts[2].clone();
            }
            // none: exhausted.
            ReprView::Atom(a) if a.atom().as_str() == "none" => break,
            // Anything else is not a valid iterator step.
            _ => return Err(badmap(iter.clone())),
        }
    }
    Ok(vec_to_list(tuples))
}

/// Drive the yielding `maps:next/1` protocol for this legacy synchronous
/// helper.
///
/// The production direct-map path above does not use this bridge. It exists
/// only because the native `maps:to_list/1` compatibility implementation also
/// accepts an already-created iterator. The loaded OTP `maps` module normally
/// lowers map traversal through `erts_internal:map_next/3`, where the
/// interpreter resumes the continuation cooperatively.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn complete_native_outcome(mut outcome: NativeOutcome) -> Result<Term, Exception> {
    loop {
        match outcome {
            NativeOutcome::Return(term) => return Ok(term),
            NativeOutcome::Except(exception) => return Err(exception),
            NativeOutcome::Yielding(mut continuation) => match continuation.resume() {
                YieldingBifStep::Yielded { .. } => {
                    outcome = NativeOutcome::Yielding(continuation);
                }
                YieldingBifStep::Complete { result, .. } => return result,
            },
            NativeOutcome::Trap(_)
            | NativeOutcome::ApplyFunCall { .. }
            | NativeOutcome::AwaitMailbox(_) => {
                return Err(Exception::badarg_no_interner());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// maps:from_keys/2
// ---------------------------------------------------------------------------

/// `maps:from_keys/2`: build a map from a list of `Keys`, all mapped to
/// `Value`.
///
/// Raises `error:badarg` when the first argument is not a proper list.
/// Duplicate keys collapse to a single entry.
#[dreamvm_bif_macro::bif(module = "maps", name = "from_keys", arity = 2, cost = 3)]
pub fn maps_from_keys(keys_list: Term, value: Term) -> Result<Term, Exception> {
    let keys = list_to_vec(&keys_list).ok_or_else(badarg)?;
    let pairs: Vec<(Term, Term)> = keys.into_iter().map(|k| (k, value.clone())).collect();
    Ok(make_map_from_unsorted(pairs))
}

// ---------------------------------------------------------------------------
// maps:size/1
// ---------------------------------------------------------------------------

/// `maps:size/1`: return the number of associations in `Map`.
///
/// Raises `error:{badmap, Map}` when the argument is not a map. (`erlang:map_size/1`
/// is a separate BIF with the same result.)
///
/// O(1) on both representations.
#[dreamvm_bif_macro::bif(module = "maps", name = "size", arity = 1, cost = 1)]
pub fn maps_size(map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    Ok(Term::from(map_repr_len(&repr) as i64))
}

// ---------------------------------------------------------------------------
// maps:is_key/2
// ---------------------------------------------------------------------------

/// `maps:is_key/2`: return `true` when `Key` is present in `Map`, else `false`.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map.
///
/// Point lookup is O(log n) and does not sort a large map.
#[dreamvm_bif_macro::bif(module = "maps", name = "is_key", arity = 2, cost = 1)]
pub fn maps_is_key(key: Term, map: Term) -> Result<Term, Exception> {
    let repr = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    let found = map_repr_contains(&repr, &key);
    Ok(bool_term(found))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build the atom `true` or `false` as a `Term`.
///
/// Uses `Term::atom` with a cached atom. Same pattern as the `is_integer`
/// BIF in `dreamvm-bif-erlang`.
pub(crate) fn bool_term(b: bool) -> Term {
    use std::sync::OnceLock;
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    static FALSE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    if b {
        let atom = TRUE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("valid"))
            .clone();
        Term::atom(atom)
    } else {
        let atom = FALSE_ATOM
            .get_or_init(|| erly_symbols::Atom::from_utf8(b"false").expect("valid"))
            .clone();
        Term::atom(atom)
    }
}

// ---------------------------------------------------------------------------
// Tests -- HamtMap path for size/1 and is_key/2 (F1 regression)
// ---------------------------------------------------------------------------

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;

    fn large_hamt(n: i64) -> Term {
        assert!(n > 32);
        let pairs: Vec<(Term, Term)> = (0..n)
            .map(|i| (Term::from(i), Term::from(i * 10)))
            .collect();
        Term::map_from_pairs(pairs)
    }

    fn int(n: i64) -> Term {
        Term::from(n)
    }

    /// `size/1` on a 50-entry HamtMap returns 50 via O(1) `len()` -- no sort.
    /// Regression test for F1.
    #[test]
    fn size_hamt_returns_correct_count() {
        let m = large_hamt(50);
        assert!(matches!(m.view(), ReprView::HamtMap(_)), "must be HamtMap");
        let result = maps_size_inner(m).expect("size must not raise");
        assert_eq!(result, int(50));
    }

    #[test]
    fn size_hamt_non_map_raises_badmap() {
        let err = maps_size_inner(int(42)).expect_err("non-map must raise");
        assert!(matches!(err, dreamvm_error::Exception { .. }));
    }

    /// `is_key/2` on a 50-entry HamtMap uses O(log n) HAMT contains_key --
    /// no sort.  Regression test for F1.
    #[test]
    fn is_key_hamt_present_returns_true() {
        let m = large_hamt(50);
        let result = maps_is_key_inner(int(25), m).expect("is_key must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "present key must return true"
        );
    }

    #[test]
    fn is_key_hamt_absent_returns_false() {
        let m = large_hamt(50);
        let result = maps_is_key_inner(int(999), m).expect("is_key must not raise");
        assert!(
            matches!(result.view(), ReprView::Atom(a) if a.atom().as_str() == "false"),
            "absent key must return false"
        );
    }

    // -----------------------------------------------------------------------
    // to_list/1 accepts iterators (OTP: MapOrIterator :: map() | iterator())
    // -----------------------------------------------------------------------

    fn atom(s: &str) -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn int_map(pairs: Vec<(i64, i64)>) -> Term {
        make_map_from_unsorted(pairs.into_iter().map(|(k, v)| (int(k), int(v))).collect())
    }

    /// `maps:to_list(maps:iterator(#{2=>20,1=>10}, ordered))` -> `[{1,10},{2,20}]`.
    #[test]
    fn to_list_accepts_ordered_iterator() {
        let m = int_map(vec![(2, 20), (1, 10)]);
        let iter = crate::iteration::maps_iterator_2_inner(m, atom("ordered")).unwrap();
        let r = maps_to_list_inner(iter).expect("to_list must accept an iterator");
        // Expect [{1,10}, {2,20}].
        let items = list_to_vec(&r).expect("result is a proper list");
        assert_eq!(items.len(), 2);
        let ReprView::Tuple(t0) = items[0].view() else {
            panic!("expected tuple");
        };
        assert_eq!(t0[0], int(1));
        assert_eq!(t0[1], int(10));
        let ReprView::Tuple(t1) = items[1].view() else {
            panic!("expected tuple");
        };
        assert_eq!(t1[0], int(2));
        assert_eq!(t1[1], int(20));
    }

    /// Exact signed-zero keys remain distinct and `maps:to_list/1` exposes
    /// OTP's exact order, `-0.0` before `+0.0`.
    ///
    /// Pinned OTP 29.0.5:
    /// `maps:to_list(#{-0.0=>neg,0.0=>pos})`
    /// returns `[{-0.0,neg},{0.0,pos}]`.
    #[test]
    fn to_list_orders_signed_zero_keys_like_otp() {
        let map = make_map_from_unsorted(vec![
            (Term::float(0.0), atom("pos")),
            (Term::float(-0.0), atom("neg")),
        ]);
        let list = maps_to_list_inner(map).expect("signed-zero map is valid");
        let items = list_to_vec(&list).expect("to_list result is proper");
        assert_eq!(items.len(), 2, "signed-zero keys are exact-distinct");

        let ReprView::Tuple(negative) = items[0].view() else {
            panic!("first item is a pair");
        };
        assert_eq!(negative[0], Term::float(-0.0));
        assert_eq!(negative[1], atom("neg"));

        let ReprView::Tuple(positive) = items[1].view() else {
            panic!("second item is a pair");
        };
        assert_eq!(positive[0], Term::float(0.0));
        assert_eq!(positive[1], atom("pos"));
    }

    /// `maps:to_list(none)` -> `[]` (an exhausted iterator).
    #[test]
    fn to_list_accepts_none_iterator() {
        let r = maps_to_list_inner(atom("none")).expect("to_list(none) must succeed");
        assert!(matches!(r.view(), ReprView::Nil), "to_list(none) is []");
    }

    /// `maps:to_list/1` on a non-map, non-iterator raises `{badmap, _}`.
    #[test]
    fn to_list_non_map_non_iterator_raises_badmap() {
        let r = maps_to_list_inner(int(42));
        assert!(r.is_err());
    }
}
