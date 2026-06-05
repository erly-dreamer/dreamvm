//! `erts_internal:*` BIFs that operate on maps.
//!
//! Currently ships `erts_internal:map_next/3` -- the iterator-protocol
//! primitive that backs `maps.beam`'s `iterator/1`, `next/1`,
//! `to_list/1`, and the user-module body of `maps:fold/3`. Implementing
//! it natively lets DREAM drop the `maps:fold/3` HO-BIF intercept so the
//! user-module body runs (its `Fun(K, V, Acc)` call uses the regular
//! `CallFun` dispatch path, not `apply_fun`, so a fun that parks on a
//! receive inside the fold no longer trips
//! `apply_fun_interp_fault`).
//!
//! ## OTP citation
//!
//! `erts/emulator/beam/erl_map.c::erts_internal_map_next_3`
//! (`erts_internal_map_next/3` BIF). Header comment at line ~3580
//! documents the two return shapes:
//!
//! ```text
//! iterator: {K1, V1, {K2, V2, none | [Path | Map]}}
//! list:     [Path, Map | [{K1,V1},{K2,V2} | Acc]]
//!           or, if no associations remain,
//!           [{K1,V1},{K2,V2} | Acc]
//! ```
//!
//! ## DREAM-specific simplifications
//!
//! OTP yields incrementally for large hashmaps (chunked by remaining
//! reduction budget, with a `Path` continuation when more work is left).
//! DREAM's `Repr::Map` is a sorted `Vec<(Term, Term)>` -- typically
//! small in practice -- so we emit the entire (path-onwards) slice in
//! one call. Path values we accept:
//!
//! - integer `0`: emit the full slice from index 0.
//! - integer `N > 0`: emit the slice from index `N` (for resume calls
//!   that future incremental work might generate).
//!
//! We do NOT implement the ordered-iterator mode where `Path` is a list
//! of keys; `maps:fold/3` and the typical Phoenix / OTP paths go
//! through `maps:iterator(Map) -> [0 | Map]` (the integer path form).
//! An ordered-iterator-using consumer falls through to badarg, which
//! signals the missing surface clearly rather than producing wrong
//! results.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};
use erly_symbols::Atom;

use crate::helpers::as_map;

/// `erts_internal:map_next/3` -- the iterator-protocol primitive.
///
/// `Path` is an integer index into the map's sorted entries (DREAM's
/// `Repr::Map` is a sorted `Vec`, so integer `N` resumes at entry `N`).
/// `Map` must be a map. `Mode` is either the atom `iterator` (return
/// the nested-tuple chain) or a list-shaped accumulator (return the
/// list-mode prepend chain).
///
/// Returns:
///
/// - iterator mode, empty slice: the atom `none`.
/// - iterator mode, non-empty slice: a 3-tuple `{K_n, V_n, NextIter}`
///   where `NextIter` is recursively the chain for the remaining
///   entries, terminating in `none`.
/// - list mode, accumulator `Acc`: `[{K_n, V_n}, ..., {K_m, V_m} | Acc]`
///   covering the slice. DREAM emits the entire remaining slice in one
///   call so there is no `[Path, Map | ...]` continuation form.
///
/// Raises `error:badarg` if `Map` is not a map, `Path` is not an
/// integer or a recognised list shape, or `Mode` is neither `iterator`
/// nor a list.
#[bif(module = "erts_internal", name = "map_next", arity = 3, cost = 2)]
pub fn bif_map_next(path: Term, map: Term, mode: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(Exception::badarg_no_interner)?;

    // Two path forms:
    //  - Integer: index into the sorted Vec (used by undefined-order iterator).
    //  - List: ordered-key path (used by ordered/reversed/fun iterators).
    if matches!(&path.0, Repr::Cons(_) | Repr::Nil) {
        // List-path form: ordered iterator (keys listed in visit order).
        // Only iterator mode is supported for list paths; list-mode
        // accumulator is not needed for ordered iterators in practice.
        if is_iterator_atom(&mode) {
            return Ok(build_iterator_chain_list_path(&pairs, &path));
        } else {
            return Err(Exception::badarg_no_interner());
        }
    }

    let start = path_to_index(&path)?;

    if is_iterator_atom(&mode) {
        Ok(build_iterator_chain(&pairs, start))
    } else if is_list_or_nil(&mode) {
        Ok(build_list_prefix(&pairs, start, mode))
    } else {
        Err(Exception::badarg_no_interner())
    }
}

/// Convert a Path term to a starting index.
///
/// Returns `Err(badarg)` for negative integers or unrecognised forms.
/// List-path form (used by ordered iterators) is handled via a separate
/// code path in `bif_map_next`; this function is only called for
/// integer paths.
fn path_to_index(path: &Term) -> Result<usize, Exception> {
    match &path.0 {
        Repr::Int(n) if *n >= 0 => Ok(*n as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Build the iterator chain for a list-path (ordered/reversed/fun iterator).
///
/// `keys_path` is a proper list of key terms; the iterator visits those keys
/// in the order they appear in the list, looking each up in `pairs`.
///
/// In iterator mode: returns the nested `{K, V, NextIter}` chain.
/// Missing keys (key in path but not in map) are silently skipped,
/// matching OTP's behaviour for maps that have been modified after the
/// iterator was created.
fn build_iterator_chain_list_path(pairs: &[(Term, Term)], keys: &Term) -> Term {
    // Collect the remaining keys.
    let mut key_list = keys;
    let mut ordered_pairs: Vec<(Term, Term)> = Vec::new();
    loop {
        match &key_list.0 {
            Repr::Nil => break,
            Repr::Cons(cell) => {
                let k = &cell.0;
                if let Some(v) = crate::helpers::map_get(pairs, k) {
                    ordered_pairs.push((k.clone(), v.clone()));
                }
                key_list = &cell.1;
            }
            _ => break, // Improper list tail -- stop.
        }
    }
    // Build the nested-tuple chain in reverse.
    let mut acc = none_atom_owned();
    for (k, v) in ordered_pairs.into_iter().rev() {
        acc = Term(Repr::Tuple(vec![k, v, acc]));
    }
    acc
}

fn none_atom_owned() -> Term {
    Term::atom(Atom::from_utf8(b"none").expect("none is a valid atom"))
}

fn is_iterator_atom(t: &Term) -> bool {
    matches!(&t.0, Repr::Atom(a) if a.atom().as_str() == "iterator")
}

fn is_list_or_nil(t: &Term) -> bool {
    matches!(t.0, Repr::Nil | Repr::Cons(_))
}

fn none_atom() -> Term {
    none_atom_owned()
}

/// Build the iterator-mode nested-tuple chain.
///
/// For a slice `[(k_s, v_s), (k_{s+1}, v_{s+1}), ..., (k_{n-1}, v_{n-1})]`,
/// returns `{k_s, v_s, {k_{s+1}, v_{s+1}, ... {k_{n-1}, v_{n-1}, none}}}`.
/// Empty slice -> `none`.
fn build_iterator_chain(pairs: &[(Term, Term)], start: usize) -> Term {
    let mut acc = none_atom();
    for i in (start..pairs.len()).rev() {
        let (k, v) = &pairs[i];
        acc = Term(Repr::Tuple(vec![k.clone(), v.clone(), acc]));
    }
    acc
}

/// Build the list-mode prefix: `[{k_s, v_s}, ..., {k_{n-1}, v_{n-1}} | Acc]`.
///
/// Walks the slice in reverse to prepend cons cells onto `Acc`, matching
/// OTP's `while(n--) { res = CONS(hp, tup, res); }` pattern.
fn build_list_prefix(pairs: &[(Term, Term)], start: usize, acc: Term) -> Term {
    let mut result = acc;
    for i in (start..pairs.len()).rev() {
        let (k, v) = &pairs[i];
        let tup = Term(Repr::Tuple(vec![k.clone(), v.clone()]));
        result = Term(Repr::Cons(Box::new((tup, result))));
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(i: i64) -> Term {
        Term(Repr::Int(i))
    }

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn map_of(pairs: Vec<(Term, Term)>) -> Term {
        crate::helpers::make_map_from_unsorted(pairs)
    }

    #[test]
    fn iterator_mode_empty_map_returns_none_atom() {
        let m = map_of(vec![]);
        let r = bif_map_next_inner(int(0), m, atom("iterator")).unwrap();
        assert!(matches!(&r.0, Repr::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_single_entry_returns_terminal_triple() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = bif_map_next_inner(int(0), m, atom("iterator")).unwrap();
        let Repr::Tuple(parts) = &r.0 else {
            panic!("expected 3-tuple, got {:?}", r.0);
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], atom("a"));
        assert_eq!(parts[1], int(1));
        // Tail should be `none`.
        assert!(matches!(&parts[2].0, Repr::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_two_entries_nests_outer_then_inner() {
        // Sorted-key order: a < b, so the chain emits a first.
        let m = map_of(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        let r = bif_map_next_inner(int(0), m, atom("iterator")).unwrap();
        let Repr::Tuple(outer) = &r.0 else {
            panic!("expected 3-tuple");
        };
        assert_eq!(outer[0], atom("a"));
        assert_eq!(outer[1], int(1));
        let Repr::Tuple(inner) = &outer[2].0 else {
            panic!("inner must be a 3-tuple, got {:?}", outer[2].0);
        };
        assert_eq!(inner[0], atom("b"));
        assert_eq!(inner[1], int(2));
        assert!(matches!(&inner[2].0, Repr::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_path_skips_initial_entries() {
        let m = map_of(vec![
            (atom("a"), int(1)),
            (atom("b"), int(2)),
            (atom("c"), int(3)),
        ]);
        // Start at index 1 -- skip 'a'; chain begins with 'b'.
        let r = bif_map_next_inner(int(1), m, atom("iterator")).unwrap();
        let Repr::Tuple(parts) = &r.0 else {
            panic!("expected 3-tuple");
        };
        assert_eq!(parts[0], atom("b"));
        assert_eq!(parts[1], int(2));
    }

    #[test]
    fn list_mode_prepends_pairs_onto_accumulator() {
        let m = map_of(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        let acc = Term(Repr::Nil);
        let r = bif_map_next_inner(int(0), m, acc).unwrap();
        // Expect: [{a,1}, {b,2}]
        let Repr::Cons(cell) = &r.0 else {
            panic!("expected cons");
        };
        let head1 = &cell.0;
        let Repr::Tuple(t1) = &head1.0 else {
            panic!("expected tuple head");
        };
        assert_eq!(t1[0], atom("a"));
        assert_eq!(t1[1], int(1));
        let Repr::Cons(cell2) = &cell.1.0 else {
            panic!("expected second cons");
        };
        let Repr::Tuple(t2) = &cell2.0.0 else {
            panic!("expected tuple in second cell");
        };
        assert_eq!(t2[0], atom("b"));
        assert_eq!(t2[1], int(2));
        assert!(matches!(cell2.1.0, Repr::Nil));
    }

    #[test]
    fn list_mode_preserves_provided_accumulator_tail() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let acc = Term(Repr::Cons(Box::new((atom("rest"), Term(Repr::Nil)))));
        let r = bif_map_next_inner(int(0), m, acc).unwrap();
        // Expect: [{a,1}, rest]
        let Repr::Cons(cell) = &r.0 else {
            panic!("expected cons");
        };
        let Repr::Tuple(t1) = &cell.0.0 else {
            panic!("expected tuple head");
        };
        assert_eq!(t1[0], atom("a"));
        let Repr::Cons(cell2) = &cell.1.0 else {
            panic!("expected tail cons");
        };
        assert_eq!(cell2.0, atom("rest"));
    }

    #[test]
    fn badarg_for_non_map() {
        let r = bif_map_next_inner(int(0), int(42), atom("iterator"));
        assert!(r.is_err());
    }

    #[test]
    fn badarg_for_negative_path() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = bif_map_next_inner(int(-1), m, atom("iterator"));
        assert!(r.is_err());
    }

    #[test]
    fn badarg_for_unrecognised_mode() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = bif_map_next_inner(int(0), m, atom("unknown_mode"));
        assert!(r.is_err());
    }
}
