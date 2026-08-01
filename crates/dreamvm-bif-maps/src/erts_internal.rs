//! `erts_internal:*` BIFs that operate on maps.
//!
//! Ships `erts_internal:map_next/3`, the iterator-protocol primitive that backs
//! the `maps` module's `iterator/1`, `next/1`, and `to_list/1`, plus the
//! user-module body of `maps:fold/3`. Implementing it natively lets the
//! `maps:fold/3` callback run on the regular call path, so a fun that parks on a
//! receive inside the fold unwinds the same way it would at any other call site.
//!
//! `map_next/3` returns bounded chunks. In iterator mode the final tuple points
//! either to `none` or to the observable `[Path | Map]` continuation. In list
//! mode an unfinished traversal returns `[Path, Map | Acc]`, which the Erlang
//! `maps:to_list/1` loop feeds back into this primitive.
//!
//! Small maps contain at most 32 associations and complete synchronously in
//! stored key order. A large map lazily retains one immutable snapshot of its
//! HAMT representation order. Building that snapshot and returning each chunk
//! are bounded scheduler operations; later traversals reuse it without sorting
//! or rebuilding the eager O(N) tuple chain.

use dreamvm_bif_macro::bif;
use dreamvm_error::{
    Exception, NativeOutcome, YieldingBifContinuation, YieldingBifStep,
    extra_reductions::charge_extra_reductions,
};
use dreamvm_term::{
    HamtIterationSnapshot, HamtIterationSnapshotBuilder, HamtIterationSnapshotData, ReprView, Term,
};
use erly_symbols::Atom;
use num_traits::ToPrimitive;

use crate::helpers::{MapRepr, map_repr, map_repr_get};

const ASSOCIATIONS_PER_CHUNK: usize = 32;
// OTP caps only the first HAMT batch at the flat-map limit. Continued integer
// paths use the remaining scheduler slice, at four reductions per association.
// The same 968-association bound keeps snapshot construction plus the first
// visible 32-association batch within one standard 4,000-reduction turn.
const SNAPSHOT_ASSOCIATIONS_PER_SLICE: usize = 1_000 - ASSOCIATIONS_PER_CHUNK;
const REDUCTIONS_PER_ASSOCIATION: u32 = 4;

/// `erts_internal:mc_iterator/1`: map-comprehension iterator entry.
///
/// Compiler-generated code for `[ Expr || K := V <- Map ]` calls this once at
/// comprehension entry. A map delegates to `map_next(0, Map, iterator)`; an
/// iterator of the form `[Path | Map]` delegates to
/// `map_next(Path, Map, iterator)` and returns `[]` on a `badarg`; an
/// already-used iterator (`{K, V, Iter}` or `none`) is returned unchanged
/// *only when it validates*, otherwise `[]`.
///
/// Non-map, non-iterator inputs return the empty list `[]` rather than raising,
/// so an empty map, an exhausted iterator, and a non-iterable value all surface
/// as "no iterations."
///
/// OTP source: `erts/preloaded/src/erts_internal.erl` `mc_iterator/1` and its
/// helper `is_map_iter/1`. The `{K, V, Iter}` clause is **not** a bare arity
/// check -- `is_map_iter({_, _, Iter}) -> is_map_iter(Iter)` recurses into the
/// continuation and only `none` or a `[Path | Map]` that `map_next/3` accepts
/// terminates it as `true`. Probed on the pinned OTP 29.0.1:
/// `erts_internal:mc_iterator({1, 2, bad})` is `[]`, and
/// `erts_internal:mc_iterator({1, 2, [99 | #{a => 1}]})` is `[]`, while
/// `{1, 2, none}` and `{1, 2, [0 | #{a => 1}]}` come back unchanged.
// `arity` is derived from the signature; `cost` of 1 is the macro default.
// `name` stays because the Rust ident is arity-decorated (`bif_mc_iterator`),
// not the BEAM name.
#[bif(
    module = "erts_internal",
    name = "mc_iterator",
    charge_owner = "continuation"
)]
pub fn bif_mc_iterator(arg: Term) -> Result<NativeOutcome, Exception> {
    // Map: delegate to map_next(0, Map, iterator).
    if map_repr(&arg).is_some() {
        let zero = Term::int(0);
        return map_next_outcome(zero, arg, iterator_atom());
    }
    // `[Path | Map]` improper-list iterator form. OTP's clause head matches any
    // cons and catches the `map_next/3` badarg, so a non-map tail is `[]` too.
    if let ReprView::Cons(cell_h, cell_t) = arg.view() {
        let path = cell_h.clone();
        let map = cell_t.clone();
        // OTP catches badarg here and returns []; we do the same.
        return Ok(map_next_outcome(path, map, iterator_atom())
            .unwrap_or_else(|_| NativeOutcome::Return(Term::nil())));
    }
    // A "used" iterator: `{K, V, Iter}` nest or `none`. Valid only when the
    // whole chain validates (OTP's `is_map_iter/1`).
    if is_map_iter(&arg) {
        return Ok(NativeOutcome::Return(arg));
    }
    // Anything else: surface as `[]` (no iterations). Matches OTP's
    // `is_map_iter -> false -> []` fall-through.
    Ok(NativeOutcome::Return(Term::nil()))
}

/// OTP's `erts_internal:is_map_iter/1`: does this term denote a live map
/// iterator?
///
/// ```erlang
/// is_map_iter({_, _, Iter}) -> is_map_iter(Iter);
/// is_map_iter(Iter) ->
///     case Iter of
///         [Path | Map] ->
///             try erts_internal:map_next(Path, Map, iterator) of _ -> true
///             catch error:badarg -> false end;
///         none -> true;
///         _ -> false
///     end.
/// ```
///
/// The `{_, _, Iter}` recursion is a loop here rather than a Rust call: the
/// nesting depth is the *input's*, and OTP walks it on a heap stack with no
/// depth ceiling, so a native recursive walk would reject input OTP accepts.
fn is_map_iter(term: &Term) -> bool {
    let mut cursor = term.clone();
    loop {
        let next = match cursor.view() {
            ReprView::Tuple(elems) if elems.len() == 3 => elems[2].clone(),
            ReprView::Cons(cell_h, cell_t) => {
                // The probe is the same one OTP performs: build the chunk and
                // discard it, so validity is decided by `map_next/3` itself
                // rather than by a re-derived copy of its argument rules.
                return map_next_outcome(cell_h.clone(), cell_t.clone(), iterator_atom()).is_ok();
            }
            ReprView::Atom(a) if a.atom().as_str() == "none" => return true,
            _ => return false,
        };
        cursor = next;
    }
}

/// `erts_internal:mc_refill/1`: advance a map-comprehension iterator.
///
/// Compiler-generated code calls this when the iterator is shaped as
/// `[Path | Map]` to fetch the next batch. It delegates to
/// `map_next(Path, Map, iterator)`.
///
/// OTP source: `erts/preloaded/src/erts_internal.erl`:
///
/// ```erlang
/// mc_refill([Path | Map]) ->
///     erts_internal:map_next(Path, Map, iterator).
/// ```
///
/// That is the only clause, and its head matches *any* cons -- the map-ness of
/// the tail is decided by `map_next/3`, which raises `error:badarg`. A non-cons
/// argument matches no clause and raises `error:function_clause`. Probed on the
/// pinned OTP 29.0.1: `erts_internal:mc_refill(42)` and
/// `erts_internal:mc_refill(#{})` are both `error:function_clause`;
/// `erts_internal:mc_refill([0 | notamap])` is `error:badarg`.
#[bif(
    module = "erts_internal",
    name = "mc_refill",
    charge_owner = "continuation"
)]
pub fn bif_mc_refill(arg: Term) -> Result<NativeOutcome, Exception> {
    if let ReprView::Cons(cell_h, cell_t) = arg.view() {
        let path = cell_h.clone();
        let map = cell_t.clone();
        return map_next_outcome(path, map, iterator_atom());
    }
    Err(Exception::function_clause_no_interner())
}

/// `erts_internal:map_next/3`: the iterator-protocol primitive.
///
/// `Path` is a non-negative integer continuation for undefined-order
/// traversal, or the remaining key list for an ordered iterator. `Map` must be
/// a map. `Mode` is either the atom `iterator` or a list-shaped accumulator.
///
/// Returns:
///
/// - iterator mode, empty slice: the atom `none`.
/// - iterator mode, non-empty slice: a bounded nested tuple chain ending in
///   `none` or `[Path | Map]`;
/// - list mode, accumulator `Acc`: either the completed pair list or
///   `[Path, Map | Acc1]` for another bounded call.
///
/// Raises `error:badarg` if `Map` is not a map, `Path` is not an
/// integer or a recognised list shape, or `Mode` is neither `iterator`
/// nor a list.
#[bif(
    module = "erts_internal",
    name = "map_next",
    cost = 1,
    charge_owner = "continuation"
)]
pub fn bif_map_next(path: Term, map: Term, mode: Term) -> Result<NativeOutcome, Exception> {
    map_next_outcome(path, map, mode)
}

fn path_to_index(path: &Term) -> Result<usize, Exception> {
    match path.view() {
        ReprView::Int(n) if n >= 0 => Ok(n as usize),
        ReprView::BigInt(n) if n.sign() != num_bigint::Sign::Minus => {
            n.to_usize().ok_or_else(Exception::badarg_no_interner)
        }
        _ => Err(Exception::badarg_no_interner()),
    }
}

fn map_next_outcome(path: Term, map: Term, mode: Term) -> Result<NativeOutcome, Exception> {
    let repr = map_repr(&map).ok_or_else(Exception::badarg_no_interner)?;
    let iterator_mode = is_iterator_atom(&mode);
    if !iterator_mode && !is_list_or_nil(&mode) {
        return Err(Exception::badarg_no_interner());
    }

    if matches!(path.view(), ReprView::Cons(_, _) | ReprView::Nil) {
        if !iterator_mode {
            return Err(Exception::badarg_no_interner());
        }
        let (result, associations) = build_ordered_chunk(&repr, &path, &map)?;
        return Ok(return_now(result, associations));
    }

    let index = path_to_index(&path)?;
    match repr {
        MapRepr::Small(pairs) => {
            // OTP flatmap paths validate a small integer at most equal to the
            // map size, but do not use it as an offset.
            if !matches!(path.view(), ReprView::Int(n) if n >= 0) || index > pairs.len() {
                return Err(Exception::badarg_no_interner());
            }
            let result = if iterator_mode {
                build_iterator_chain(pairs, none_atom())
            } else {
                build_list_prefix(pairs, mode)
            };
            Ok(return_now(result, pairs.len()))
        }
        MapRepr::Large(hamt) => {
            if index > hamt.len() {
                return Err(Exception::badarg_no_interner());
            }
            match map
                .hamt_iteration_snapshot()
                .expect("a large map has HAMT storage")
            {
                HamtIterationSnapshot::Ready(snapshot) => {
                    let (result, associations) =
                        build_hamt_chunk(&snapshot, index, map, mode, iterator_mode);
                    Ok(return_now(result, associations))
                }
                HamtIterationSnapshot::Building(builder) => Ok(start_snapshot_build(
                    builder,
                    index,
                    map,
                    mode,
                    iterator_mode,
                )),
            }
        }
    }
}

fn build_ordered_chunk(
    repr: &MapRepr<'_>,
    keys: &Term,
    map: &Term,
) -> Result<(Term, usize), Exception> {
    let mut key_list = keys;
    let mut pairs = Vec::with_capacity(ASSOCIATIONS_PER_CHUNK);
    while pairs.len() < ASSOCIATIONS_PER_CHUNK {
        match key_list.view() {
            ReprView::Nil => {
                return Ok((build_iterator_chain(&pairs, none_atom()), pairs.len()));
            }
            ReprView::Cons(cell_h, cell_t) => {
                let value = map_repr_get(repr, cell_h).ok_or_else(Exception::badarg_no_interner)?;
                pairs.push((cell_h.clone(), value.clone()));
                key_list = cell_t;
            }
            _ => return Err(Exception::badarg_no_interner()),
        }
    }

    let tail = match key_list.view() {
        ReprView::Nil => none_atom(),
        ReprView::Cons(_, _) => Term::cons(key_list.clone(), map.clone()),
        _ => return Err(Exception::badarg_no_interner()),
    };
    let count = pairs.len();
    Ok((build_iterator_chain(&pairs, tail), count))
}

fn none_atom() -> Term {
    Term::atom(Atom::from_utf8(b"none").expect("none is a valid atom"))
}

fn iterator_atom() -> Term {
    Term::atom(Atom::from_utf8(b"iterator").expect("iterator is a valid atom"))
}

fn is_iterator_atom(t: &Term) -> bool {
    matches!(t.view(), ReprView::Atom(a) if a.atom().as_str() == "iterator")
}

fn is_list_or_nil(t: &Term) -> bool {
    matches!(t.view(), ReprView::Nil | ReprView::Cons(_, _))
}

fn build_iterator_chain(pairs: &[(Term, Term)], mut tail: Term) -> Term {
    for (k, v) in pairs.iter().rev() {
        tail = Term::tuple3(k.clone(), v.clone(), tail);
    }
    tail
}

fn build_list_prefix(pairs: &[(Term, Term)], mut acc: Term) -> Term {
    for (k, v) in pairs.iter().rev() {
        let pair = Term::tuple2(k.clone(), v.clone());
        acc = Term::cons(pair, acc);
    }
    acc
}

fn build_hamt_chunk(
    snapshot: &HamtIterationSnapshotData,
    index: usize,
    map: Term,
    mode: Term,
    iterator_mode: bool,
) -> (Term, usize) {
    let association_limit = if index == 0 {
        ASSOCIATIONS_PER_CHUNK
    } else {
        SNAPSHOT_ASSOCIATIONS_PER_SLICE
    };
    if iterator_mode {
        let end = index.saturating_add(association_limit).min(snapshot.len());
        let tail = if end == snapshot.len() {
            none_atom()
        } else {
            Term::cons(index_term(end), map)
        };
        let pairs = snapshot_pairs(snapshot, index, end);
        (build_iterator_chain(&pairs, tail), end - index)
    } else {
        let end = if index == 0 { snapshot.len() } else { index };
        let start = end.saturating_sub(association_limit);
        let pairs = snapshot_pairs(snapshot, start, end);
        let result = build_list_prefix(&pairs, mode);
        if start == 0 {
            (result, end)
        } else {
            let continuation = Term::cons(index_term(start), Term::cons(map, result));
            (continuation, end - start)
        }
    }
}

fn snapshot_pairs(
    snapshot: &HamtIterationSnapshotData,
    start: usize,
    end: usize,
) -> Vec<(Term, Term)> {
    (start..end)
        .map(|index| {
            let (key, value) = snapshot
                .get(index)
                .expect("validated snapshot range is populated");
            (key.clone(), value.clone())
        })
        .collect()
}

fn index_term(index: usize) -> Term {
    i64::try_from(index)
        .map(Term::int)
        .unwrap_or_else(|_| Term::from(num_bigint::BigInt::from(index)))
}

fn return_now(result: Term, associations: usize) -> NativeOutcome {
    charge_extra_reductions(reductions_for(associations));
    NativeOutcome::Return(result)
}

fn reductions_for(associations: usize) -> u32 {
    u32::try_from(associations)
        .unwrap_or(u32::MAX / REDUCTIONS_PER_ASSOCIATION)
        .saturating_mul(REDUCTIONS_PER_ASSOCIATION)
}

fn start_snapshot_build(
    builder: HamtIterationSnapshotBuilder,
    index: usize,
    map: Term,
    mode: Term,
    iterator_mode: bool,
) -> NativeOutcome {
    let mut continuation = Box::new(MapSnapshotContinuation {
        builder,
        index,
        map,
        mode,
        iterator_mode,
    });
    match continuation.resume() {
        YieldingBifStep::Yielded { reductions } => {
            charge_extra_reductions(reductions);
            NativeOutcome::Yielding(continuation)
        }
        YieldingBifStep::Complete { result, reductions } => {
            charge_extra_reductions(reductions);
            match result {
                Ok(value) => NativeOutcome::Return(value),
                Err(exception) => NativeOutcome::Except(exception),
            }
        }
    }
}

struct MapSnapshotContinuation {
    builder: HamtIterationSnapshotBuilder,
    index: usize,
    map: Term,
    mode: Term,
    iterator_mode: bool,
}

impl YieldingBifContinuation for MapSnapshotContinuation {
    fn resume(&mut self) -> YieldingBifStep {
        let before = self.builder.remaining();
        let snapshot = self.builder.advance(SNAPSHOT_ASSOCIATIONS_PER_SLICE);
        let copied = before - self.builder.remaining();
        let Some(snapshot) = snapshot else {
            return YieldingBifStep::Yielded {
                reductions: reductions_for(copied),
            };
        };

        let map = self.map.clone();
        let mode = std::mem::replace(&mut self.mode, Term::nil());
        let (result, associations) =
            build_hamt_chunk(&snapshot, self.index, map, mode, self.iterator_mode);
        YieldingBifStep::Complete {
            result: Ok(result),
            reductions: reductions_for(copied.saturating_add(associations)),
        }
    }

    fn term_roots_mut(&mut self) -> Box<dyn Iterator<Item = &mut Term> + '_> {
        Box::new([&mut self.map, &mut self.mode].into_iter())
    }

    fn term_root_count(&self) -> usize {
        2
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(mut outcome: NativeOutcome) -> Result<Term, Exception> {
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
                _ => panic!("map iteration never performs I/O or applies a fun"),
            }
        }
    }

    fn run(path: Term, map: Term, mode: Term) -> Result<Term, Exception> {
        complete(bif_map_next_inner(path, map, mode)?)
    }

    fn int(i: i64) -> Term {
        Term::int(i)
    }

    fn atom(s: &str) -> Term {
        Term::atom(Atom::from_utf8(s.as_bytes()).unwrap())
    }

    fn map_of(pairs: Vec<(Term, Term)>) -> Term {
        crate::helpers::make_map_from_unsorted(pairs)
    }

    fn int_map(size: usize) -> Term {
        map_of(
            (0..size)
                .map(|index| (int(index as i64), int(index as i64 * 10)))
                .collect(),
        )
    }

    fn tuple_chunk(mut term: &Term) -> (Vec<Term>, Term) {
        let mut keys = Vec::new();
        loop {
            match term.view() {
                ReprView::Tuple(parts) if parts.len() == 3 => {
                    keys.push(parts[0].clone());
                    term = &parts[2];
                }
                _ => return (keys, term.clone()),
            }
        }
    }

    #[test]
    fn iterator_mode_empty_map_returns_none_atom() {
        let m = map_of(vec![]);
        let r = run(int(0), m, atom("iterator")).unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn iterator_mode_single_entry_returns_terminal_triple() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = run(int(0), m, atom("iterator")).unwrap();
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
        let r = run(int(0), m, atom("iterator")).unwrap();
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
    fn flatmap_integer_path_is_validation_not_an_offset() {
        let m = map_of(vec![
            (atom("a"), int(1)),
            (atom("b"), int(2)),
            (atom("c"), int(3)),
        ]);
        // OTP flatmaps validate 1 <= size but still emit the complete map.
        let r = run(int(1), m, atom("iterator")).unwrap();
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected 3-tuple");
        };
        assert_eq!(parts[0], atom("a"));
        assert_eq!(parts[1], int(1));
    }

    #[test]
    fn list_mode_prepends_pairs_onto_accumulator() {
        let m = map_of(vec![(atom("a"), int(1)), (atom("b"), int(2))]);
        let acc = Term::nil();
        let r = run(int(0), m, acc).unwrap();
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
        let r = run(int(0), m, acc).unwrap();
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
        let r = run(path, m, atom("iterator")).unwrap();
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

    #[test]
    fn large_iterator_returns_bounded_chunks_and_visits_every_entry_once() {
        let map = int_map(100);
        let first = run(int(0), map.clone(), atom("iterator")).unwrap();
        let (first_keys, first_tail) = tuple_chunk(&first);
        assert_eq!(first_keys.len(), ASSOCIATIONS_PER_CHUNK);
        let ReprView::Cons(path, tail_map) = first_tail.view() else {
            panic!("an unfinished HAMT chunk must end in [Path | Map]")
        };
        assert_eq!(path.as_int(), Some(ASSOCIATIONS_PER_CHUNK as i64));
        assert_eq!(*tail_map, map);

        let mut seen = std::collections::HashSet::new();
        let mut current = first;
        loop {
            let (keys, tail) = tuple_chunk(&current);
            for key in keys {
                assert!(seen.insert(key.as_int().unwrap()), "duplicate iterator key");
            }
            match tail.view() {
                ReprView::Atom(atom) if atom.atom().as_str() == "none" => break,
                ReprView::Cons(path, tail_map) => {
                    current = run(path.clone(), tail_map.clone(), atom("iterator")).unwrap();
                }
                _ => panic!("unexpected iterator tail {tail:?}"),
            }
        }
        assert_eq!(seen.len(), 100);
        assert!((0..100).all(|key| seen.contains(&key)));
    }

    #[test]
    fn continued_hamt_paths_use_the_remaining_reduction_slice() {
        let map = int_map(1_000);
        // Publish the cache once so this test isolates visible-batch charging.
        let _ = run(int(0), map.clone(), atom("iterator")).unwrap();
        let _ = dreamvm_error::extra_reductions::take_extra_reductions();

        let NativeOutcome::Return(first) =
            bif_map_next_inner(int(0), map.clone(), atom("iterator")).unwrap()
        else {
            panic!("a warm snapshot returns immediately")
        };
        assert_eq!(
            dreamvm_error::extra_reductions::take_extra_reductions(),
            reductions_for(ASSOCIATIONS_PER_CHUNK)
        );
        let (first_keys, first_tail) = tuple_chunk(&first);
        assert_eq!(first_keys.len(), ASSOCIATIONS_PER_CHUNK);
        let ReprView::Cons(path, continued_map) = first_tail.view() else {
            panic!("the first batch must retain a continuation")
        };
        assert_eq!(path.as_int(), Some(ASSOCIATIONS_PER_CHUNK as i64));

        let NativeOutcome::Return(second) =
            bif_map_next_inner(path.clone(), continued_map.clone(), atom("iterator")).unwrap()
        else {
            panic!("a warm continued snapshot returns immediately")
        };
        assert_eq!(
            dreamvm_error::extra_reductions::take_extra_reductions(),
            reductions_for(SNAPSHOT_ASSOCIATIONS_PER_SLICE)
        );
        let (second_keys, second_tail) = tuple_chunk(&second);
        assert_eq!(second_keys.len(), SNAPSHOT_ASSOCIATIONS_PER_SLICE);
        assert!(matches!(
            second_tail.view(),
            ReprView::Atom(atom) if atom.atom().as_str() == "none"
        ));

        let NativeOutcome::Return(first_list) =
            bif_map_next_inner(int(0), map, Term::nil()).unwrap()
        else {
            panic!("warm list mode returns immediately")
        };
        assert_eq!(
            dreamvm_error::extra_reductions::take_extra_reductions(),
            reductions_for(ASSOCIATIONS_PER_CHUNK)
        );
        let ReprView::Cons(list_path, rest) = first_list.view() else {
            panic!("unfinished list mode begins with its path")
        };
        let ReprView::Cons(list_map, acc) = rest.view() else {
            panic!("unfinished list mode retains [Path, Map | Acc]")
        };
        assert_eq!(
            list_path.as_int(),
            Some(SNAPSHOT_ASSOCIATIONS_PER_SLICE as i64)
        );
        let NativeOutcome::Return(completed_list) =
            bif_map_next_inner(list_path.clone(), list_map.clone(), acc.clone()).unwrap()
        else {
            panic!("warm continued list mode returns immediately")
        };
        assert_eq!(
            dreamvm_error::extra_reductions::take_extra_reductions(),
            reductions_for(SNAPSHOT_ASSOCIATIONS_PER_SLICE)
        );
        assert_eq!(
            crate::helpers::list_to_vec(&completed_list)
                .expect("completed list-mode traversal is proper")
                .len(),
            1_000
        );
    }

    #[test]
    fn large_list_mode_uses_otp_continuation_shape_and_matches_iterator_order() {
        let map = int_map(100);
        let iterator = run(int(0), map.clone(), atom("iterator")).unwrap();
        let mut expected = Vec::new();
        let mut current = iterator;
        loop {
            let (keys, tail) = tuple_chunk(&current);
            expected.extend(keys.into_iter().map(|key| key.as_int().unwrap()));
            match tail.view() {
                ReprView::Atom(atom) if atom.atom().as_str() == "none" => break,
                ReprView::Cons(path, tail_map) => {
                    current = run(path.clone(), tail_map.clone(), atom("iterator")).unwrap();
                }
                _ => panic!("unexpected iterator tail"),
            }
        }

        let mut list_result = run(int(0), map.clone(), Term::nil()).unwrap();
        loop {
            let ReprView::Cons(path, rest) = list_result.view() else {
                break;
            };
            let ReprView::Cons(continued_map, acc) = rest.view() else {
                break;
            };
            if path.as_int().is_none() || !continued_map.is_map() {
                break;
            }
            list_result = run(path.clone(), continued_map.clone(), acc.clone()).unwrap();
        }

        let pairs = crate::helpers::list_to_vec(&list_result).expect("completed pair list");
        let actual: Vec<i64> = pairs
            .iter()
            .map(|pair| match pair.view() {
                ReprView::Tuple(parts) if parts.len() == 2 => parts[0].as_int().unwrap(),
                _ => panic!("expected key/value tuple"),
            })
            .collect();
        assert_eq!(actual, expected);
    }

    #[test]
    fn snapshot_construction_yields_after_a_bounded_slice() {
        let map = int_map(SNAPSHOT_ASSOCIATIONS_PER_SLICE + 1);
        let outcome = bif_map_next_inner(int(0), map, atom("iterator")).unwrap();
        let NativeOutcome::Yielding(mut continuation) = outcome else {
            panic!("a snapshot larger than one slice must yield")
        };
        match continuation.resume() {
            YieldingBifStep::Complete { result, reductions } => {
                let result = result.expect("valid map completes");
                let (keys, _) = tuple_chunk(&result);
                assert_eq!(keys.len(), ASSOCIATIONS_PER_CHUNK);
                assert_eq!(
                    reductions,
                    reductions_for(1 + ASSOCIATIONS_PER_CHUNK),
                    "the final slice charges only work completed in that slice"
                );
            }
            YieldingBifStep::Yielded { .. } => panic!("one entry remained after the first slice"),
        }
    }

    #[test]
    fn persistent_mutation_starts_with_an_empty_iteration_cache() {
        let map = int_map(64);
        let _ = run(int(0), map.clone(), atom("iterator")).unwrap();
        assert!(matches!(
            map.hamt_iteration_snapshot(),
            Some(HamtIterationSnapshot::Ready(_))
        ));

        let changed = map
            .hamt_map_without(&int(63))
            .expect("source is a retained HAMT");
        assert!(matches!(
            changed.hamt_iteration_snapshot(),
            Some(HamtIterationSnapshot::Building(_))
        ));
        assert_eq!(
            crate::helpers::map_repr_len(&map_repr(&changed).unwrap()),
            63
        );
    }

    #[test]
    fn undefined_iteration_is_a_complete_permutation_across_hamt_sizes() {
        for size in [33usize, 64, 967, 968, 969, 1_937] {
            let map = int_map(size);
            let mut current = run(int(0), map, atom("iterator")).unwrap();
            let mut seen = std::collections::HashMap::new();
            loop {
                match current.view() {
                    ReprView::Tuple(parts) if parts.len() == 3 => {
                        let key = parts[0].as_int().expect("integer fixture key");
                        let value = parts[1].as_int().expect("integer fixture value");
                        assert_eq!(value, key * 10);
                        assert!(seen.insert(key, value).is_none(), "duplicate key {key}");
                        current = parts[2].clone();
                    }
                    ReprView::Cons(path, map) => {
                        current = run(path.clone(), map.clone(), atom("iterator")).unwrap();
                    }
                    ReprView::Atom(atom) if atom.atom().as_str() == "none" => break,
                    _ => panic!("unexpected iterator shape at size {size}"),
                }
            }
            assert_eq!(seen.len(), size);
            assert!((0..size as i64).all(|key| seen.get(&key) == Some(&(key * 10))));
        }
    }

    // -----------------------------------------------------------------------
    // mc_refill/1 and mc_iterator/1 clause shapes
    //
    // Expected values probed against the pinned OTP 29.0.1 (see the doc
    // comments on `bif_mc_refill` / `bif_mc_iterator` for the exact probes).
    // -----------------------------------------------------------------------

    fn reason_atom(e: &Exception) -> Option<String> {
        match e.value.view() {
            ReprView::Atom(a) => Some(a.atom().as_str().to_string()),
            _ => None,
        }
    }

    fn refill(arg: Term) -> Result<Term, Exception> {
        complete(bif_mc_refill_inner(arg)?)
    }

    fn iterator(arg: Term) -> Term {
        complete(bif_mc_iterator_inner(arg).expect("mc_iterator never raises"))
            .expect("mc_iterator never raises")
    }

    #[test]
    fn mc_refill_non_cons_is_function_clause() {
        // OTP: `mc_refill([Path | Map])` is the only clause, so a non-cons
        // matches nothing. `erts_internal:mc_refill(42)` -> function_clause.
        for arg in [int(42), atom("none"), map_of(vec![]), Term::nil()] {
            let err = refill(arg.clone()).expect_err("non-cons must raise");
            assert_eq!(
                reason_atom(&err).as_deref(),
                Some("function_clause"),
                "mc_refill({arg:?}) must be function_clause, not badarg"
            );
        }
    }

    #[test]
    fn mc_refill_cons_with_non_map_tail_is_badarg() {
        // OTP: the clause head matches, then `map_next/3` raises badarg.
        let err = refill(Term::cons(int(0), atom("notamap"))).expect_err("non-map tail raises");
        assert_eq!(reason_atom(&err).as_deref(), Some("badarg"));
    }

    #[test]
    fn mc_refill_cons_with_map_tail_advances() {
        let m = map_of(vec![(atom("a"), int(1))]);
        let r = refill(Term::cons(int(0), m)).expect("valid iterator refills");
        let ReprView::Tuple(parts) = r.view() else {
            panic!("expected a 3-tuple, got {r:?}");
        };
        assert_eq!(parts[0], atom("a"));
        assert_eq!(parts[1], int(1));
    }

    #[test]
    fn mc_iterator_validates_a_used_iterator_chain_recursively() {
        // `{1, 2, bad}` -> [] (is_map_iter(bad) is false).
        assert_eq!(
            iterator(Term::tuple3(int(1), int(2), atom("bad"))),
            Term::nil()
        );
        // `{1, 2, none}` -> unchanged.
        let ok = Term::tuple3(int(1), int(2), atom("none"));
        assert_eq!(iterator(ok.clone()), ok);
        // Nested triples recurse to the terminal `none`.
        let nested = Term::tuple3(int(1), int(2), Term::tuple3(int(3), int(4), atom("none")));
        assert_eq!(iterator(nested.clone()), nested);
        // A triple whose tail is a valid `[Path | Map]` continuation is kept ...
        let m = map_of(vec![(atom("a"), int(1))]);
        let live = Term::tuple3(int(1), int(2), Term::cons(int(0), m.clone()));
        assert_eq!(iterator(live.clone()), live);
        // ... and one whose continuation `map_next/3` rejects is dropped.
        let stale = Term::tuple3(int(1), int(2), Term::cons(int(99), m));
        assert_eq!(iterator(stale), Term::nil());
    }

    #[test]
    fn mc_iterator_bare_none_and_non_iterators() {
        assert_eq!(iterator(atom("none")), atom("none"));
        assert_eq!(iterator(int(42)), Term::nil());
        // A cons whose tail is not a map is `[]` (OTP catches the badarg).
        assert_eq!(iterator(Term::cons(int(0), atom("notamap"))), Term::nil());
    }
}
