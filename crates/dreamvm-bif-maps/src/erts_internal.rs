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
//! - list of keys (ordered/reversed/fun iterators): visit the keys in the
//!   order they appear in the path. Matching OTP's `ordered_badarg` branch, a
//!   key in the path that is **absent** from the map, or an **improper tail**,
//!   raises `badarg` -- it is not silently skipped or truncated.

use dreamvm_bif_macro::bif;
use dreamvm_error::Exception;
use dreamvm_term::{ReprView, Term};
use erly_symbols::Atom;

use crate::helpers::as_map;

/// `erts_internal:mc_iterator/1` -- map-comprehension iterator entry.
///
/// Compiler-generated code for `[ ... || K := V <- Map ]` calls this once
/// at comprehension entry. OTP source (`erts/preloaded/src/erts_internal.erl`):
///
/// ```erlang
/// mc_iterator(Map) when is_map(Map) ->
///     erts_internal:map_next(0, Map, iterator);
/// mc_iterator([Path | Map]) ->
///     try erts_internal:map_next(Path, Map, iterator) of
///         Iter -> Iter
///     catch error:badarg -> [] end;
/// mc_iterator(MapIter) ->
///     case is_map_iter(MapIter) of
///         true -> MapIter;
///         false -> []
///     end.
/// ```
///
/// Returns whatever `map_next/3` produces: the atom `none` (empty map),
/// or a `{K, V, NextIter}` triple chain.
///
/// Non-map or non-iterator inputs return the empty list `[]`, not `false`.
/// The compiler-generated comprehension code reaches a `bad_generator`
/// error path only when this returns `[]` AND the original argument was
/// not iterable -- but the outer test for the comprehension's first
/// `is_nil` check matches an empty result either way, so an empty map /
/// empty iterator / non-iterable all surface as "no iterations" without
/// raising. (The compiler emits a `bad_generator` error only on the
/// inner lambda when the iterator state shape is unrecognised, not
/// here.)
// `arity` is derived from the signature; `cost` of 1 is the macro default.
// `name` stays because the Rust ident is arity-decorated (`bif_mc_iterator`),
// not the BEAM name.
#[bif(module = "erts_internal", name = "mc_iterator")]
pub fn bif_mc_iterator(arg: Term) -> Result<Term, Exception> {
    // Map: delegate to map_next(0, Map, iterator).
    if as_map(&arg).is_some() {
        let zero = Term::int(0);
        let iterator_atom =
            Term::atom(Atom::from_utf8(b"iterator").expect("iterator is a valid atom"));
        return bif_map_next_inner(zero, arg, iterator_atom);
    }
    // `[Path | Map]` improper-list iterator form.
    if let ReprView::Cons(cell_h, cell_t) = arg.view()
        && as_map(cell_t).is_some()
    {
        let path = cell_h.clone();
        let map = cell_t.clone();
        let iterator_atom =
            Term::atom(Atom::from_utf8(b"iterator").expect("iterator is a valid atom"));
        // OTP catches badarg here and returns []; we do the same.
        return Ok(bif_map_next_inner(path, map, iterator_atom).unwrap_or_else(|_| Term::nil()));
    }
    // `{K, V, Iter}` triple form: valid iterator -- return as-is.
    if let ReprView::Tuple(elems) = arg.view()
        && elems.len() == 3
    {
        return Ok(arg);
    }
    // `none`: valid iterator (exhausted).
    if matches!(arg.view(), ReprView::Atom(a) if a.atom().as_str() == "none") {
        return Ok(arg);
    }
    // Anything else: surface as `[]` (no iterations). Matches OTP's
    // `is_map_iter -> false -> []` fall-through.
    Ok(Term::nil())
}

/// `erts_internal:mc_refill/1` -- advance a map-comprehension iterator.
///
/// Compiler-generated code calls this when the iterator is shaped as
/// `[Path | Map]` (i.e. needs a refill batch). OTP source:
///
/// ```erlang
/// mc_refill([Path | Map]) ->
///     erts_internal:map_next(Path, Map, iterator).
/// ```
///
/// Raises `error:badarg` for any non-`[Path | Map]` input -- matching
/// OTP, which has only one clause and crashes on a shape mismatch.
#[bif(module = "erts_internal", name = "mc_refill")]
pub fn bif_mc_refill(arg: Term) -> Result<Term, Exception> {
    if let ReprView::Cons(cell_h, cell_t) = arg.view()
        && as_map(cell_t).is_some()
    {
        let path = cell_h.clone();
        let map = cell_t.clone();
        let iterator_atom =
            Term::atom(Atom::from_utf8(b"iterator").expect("iterator is a valid atom"));
        return bif_map_next_inner(path, map, iterator_atom);
    }
    Err(Exception::badarg_no_interner())
}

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
// `arity` derived (3); `cost = 2` kept -- it is not the default.
#[bif(module = "erts_internal", name = "map_next", cost = 2)]
pub fn bif_map_next(path: Term, map: Term, mode: Term) -> Result<Term, Exception> {
    let pairs = as_map(&map).ok_or_else(Exception::badarg_no_interner)?;

    // Two path forms:
    //  - Integer: index into the sorted Vec (used by undefined-order iterator).
    //  - List: ordered-key path (used by ordered/reversed/fun iterators).
    if matches!(path.view(), ReprView::Cons(_, _) | ReprView::Nil) {
        // List-path form: ordered iterator (keys listed in visit order).
        // Only iterator mode is supported for list paths; list-mode
        // accumulator is not needed for ordered iterators in practice.
        if is_iterator_atom(&mode) {
            return build_iterator_chain_list_path(&pairs, &path);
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
    match path.view() {
        ReprView::Int(n) if n >= 0 => Ok(n as usize),
        _ => Err(Exception::badarg_no_interner()),
    }
}

/// Build the iterator chain for a list-path (ordered/reversed/fun iterator).
///
/// `keys` is a proper list of key terms; the iterator visits those keys in the
/// order they appear in the list, looking each up in `pairs`.
///
/// In iterator mode: returns the nested `{K, V, NextIter}` chain.
///
/// OTP (`erts/emulator/beam/erl_map.c::erts_internal_map_next_3`, the
/// `is_list(path)` branch) raises `badarg` if a key in the path is **not
/// present** in the map (`if (!value) goto ordered_badarg`) or if the path is
/// an **improper list** (`is_nil`/`is_list` exhausted but tail non-nil). DREAM
/// matches that: a stale or malformed ordered-iterator path is a hard error,
/// not a silent skip/truncate.
fn build_iterator_chain_list_path(pairs: &[(Term, Term)], keys: &Term) -> Result<Term, Exception> {
    // Collect the keys in visit order; every key must resolve in the map.
    let mut key_list = keys;
    let mut ordered_pairs: Vec<(Term, Term)> = Vec::new();
    loop {
        match key_list.view() {
            ReprView::Nil => break,
            ReprView::Cons(cell_h, cell_t) => {
                let k = cell_h;
                match crate::helpers::map_get(pairs, k) {
                    Some(v) => ordered_pairs.push((k.clone(), v.clone())),
                    // Key in the path but absent from the map: OTP raises badarg.
                    None => return Err(Exception::badarg_no_interner()),
                }
                key_list = cell_t;
            }
            // Improper list tail (e.g. `[1 | 2]`): OTP raises badarg.
            _ => return Err(Exception::badarg_no_interner()),
        }
    }
    // Build the nested-tuple chain in reverse via the inline tuple3
    // constructor (no per-tuple Vec malloc).
    let mut acc = none_atom_owned();
    for (k, v) in ordered_pairs.into_iter().rev() {
        acc = Term::tuple3(k, v, acc);
    }
    Ok(acc)
}

fn none_atom_owned() -> Term {
    Term::atom(Atom::from_utf8(b"none").expect("none is a valid atom"))
}

fn is_iterator_atom(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "iterator")
}

fn is_list_or_nil(t: &Term) -> bool {
    matches!(t.view(), ReprView::Nil | ReprView::Cons(_, _))
}

fn none_atom() -> Term {
    none_atom_owned()
}

/// Build the iterator-mode nested-tuple chain.
///
/// For a slice `[(k_s, v_s), (k_{s+1}, v_{s+1}), ..., (k_{n-1}, v_{n-1})]`,
/// returns `{k_s, v_s, {k_{s+1}, v_{s+1}, ... {k_{n-1}, v_{n-1}, none}}}`.
/// Empty slice -> `none`.
///
/// Perf: builds each 3-tuple via `Term::tuple3`, which writes the inline
/// `SmallVec<[Term; 4]>` store directly (no transient `Vec<Term>` malloc
/// per tuple). This is the `maps:fold/3` / `map/2` / `filter/2` hot path.
fn build_iterator_chain(pairs: &[(Term, Term)], start: usize) -> Term {
    let mut acc = none_atom();
    for i in (start..pairs.len()).rev() {
        let (k, v) = &pairs[i];
        acc = Term::tuple3(k.clone(), v.clone(), acc);
    }
    acc
}

/// Build the list-mode prefix: `[{k_s, v_s}, ..., {k_{n-1}, v_{n-1}} | Acc]`.
///
/// Walks the slice in reverse to prepend cons cells onto `Acc`, matching
/// OTP's `while(n--) { res = CONS(hp, tup, res); }` pattern.
///
/// Perf: builds each 2-tuple via `Term::tuple2` (inline SmallVec, no
/// per-tuple Vec malloc).
fn build_list_prefix(pairs: &[(Term, Term)], start: usize, acc: Term) -> Term {
    let mut result = acc;
    for i in (start..pairs.len()).rev() {
        let (k, v) = &pairs[i];
        let tup = Term::tuple2(k.clone(), v.clone());
        result = Term::cons(tup, result);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn int(i: i64) -> Term {
        Term::int(i)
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
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_single_entry_returns_terminal_triple() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = bif_map_next_inner(int(0), m, atom("iterator")).unwrap();
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple, got {:?}", r);
        };
        assert_eq!(parts.len(), 3);
        assert_eq!(parts[0], atom("a"));
        assert_eq!(parts[1], int(1));
        // Tail should be `none`.
        assert!(matches!(parts[2].view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_two_entries_nests_outer_then_inner() {
        // Sorted-key order: a < b, so the chain emits a first.
        let m = map_of(vec![(atom("b"), int(2)), (atom("a"), int(1))]);
        let r = bif_map_next_inner(int(0), m, atom("iterator")).unwrap();
        let ReprView::Tuple(outer) = r.view() else {
            panic!("expected 3-tuple");
        };
        assert_eq!(outer[0], atom("a"));
        assert_eq!(outer[1], int(1));
        let ReprView::Tuple(inner) = outer[2].view() else {
            panic!("inner must be a 3-tuple, got {:?}", outer[2]);
        };
        assert_eq!(inner[0], atom("b"));
        assert_eq!(inner[1], int(2));
        assert!(matches!(inner[2].view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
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
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple");
        };
        assert_eq!(parts[0], atom("b"));
        assert_eq!(parts[1], int(2));
    }

    #[test]
    fn list_mode_prepends_pairs_onto_accumulator() {
        let m = map_of(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        let acc = Term::nil();
        let r = bif_map_next_inner(int(0), m, acc).unwrap();
        // Expect: [{a,1}, {b,2}]
        let ReprView::Cons(cell_h, cell_t) = r.view() else {
            panic!("expected cons");
        };
        let head1 = cell_h;
        let ReprView::Tuple(t1) = head1.view() else {
            panic!("expected tuple head");
        };
        assert_eq!(t1[0], atom("a"));
        assert_eq!(t1[1], int(1));
        let ReprView::Cons(cell2_h, cell2_t) = cell_t.view() else {
            panic!("expected second cons");
        };
        let ReprView::Tuple(t2) = cell2_h.view() else {
            panic!("expected tuple in second cell");
        };
        assert_eq!(t2[0], atom("b"));
        assert_eq!(t2[1], int(2));
        assert!(matches!(cell2_t.view(), ReprView::Nil));
    }

    #[test]
    fn list_mode_preserves_provided_accumulator_tail() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let acc = Term::cons(atom("rest"), Term::nil());
        let r = bif_map_next_inner(int(0), m, acc).unwrap();
        // Expect: [{a,1}, rest]
        let ReprView::Cons(head, tail) = r.view() else {
            panic!("expected cons");
        };
        let ReprView::Tuple(t1) = head.view() else {
            panic!("expected tuple head");
        };
        assert_eq!(t1[0], atom("a"));
        let ReprView::Cons(head2, _tail2) = tail.view() else {
            panic!("expected tail cons");
        };
        assert_eq!(*head2, atom("rest"));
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

    #[test]
    fn list_path_well_formed_builds_chain_in_path_order() {
        // [2, 1] visits key 2 then key 1.
        let m = map_of(vec![(int(1), int(10)), (int(2), int(20))]);
        let path = Term::cons(int(2), Term::cons(int(1), Term::nil()));
        let r = bif_map_next_inner(path, m, atom("iterator")).unwrap();
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple, got {:?}", r);
        };
        assert_eq!(parts[0], int(2), "path order: key 2 visited first");
        assert_eq!(parts[1], int(20));
    }

    #[test]
    fn list_path_missing_key_raises_badarg() {
        // OTP: a key in the path but absent from the map raises badarg
        // (erl_map.c `if (!value) goto ordered_badarg`).
        let m = map_of(vec![(int(1), int(10))]);
        // path [2] -- key 2 is not in the map.
        let path = Term::cons(int(2), Term::nil());
        let r = bif_map_next_inner(path, m, atom("iterator"));
        assert!(r.is_err(), "missing key in path must raise badarg");
    }

    #[test]
    fn list_path_improper_tail_raises_badarg() {
        // OTP: an improper-list path (e.g. [1 | 2]) raises badarg.
        let m = map_of(vec![(int(1), int(10))]);
        // path [1 | 2] -- improper list.
        let path = Term::cons(int(1), int(2));
        let r = bif_map_next_inner(path, m, atom("iterator"));
        assert!(r.is_err(), "improper-list path must raise badarg");
    }
}
