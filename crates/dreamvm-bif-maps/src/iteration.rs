//! Iteration BIFs: `keys/1`, `values/1`, `iterator/1`, `iterator/2`, `next/1`.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::sync::OnceLock;

#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{
    BifArgAccessRejection, BifArgs, ExceptionSpec, NativeCall, NativeCallInstallRejection,
};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::YieldingMapSnapshotRole;
use dreamvm_error::{Exception, NativeOutcome};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{
    LexicalTermClass, RegionSetTermBuildRejection, RegionSetTermProjectionRejection,
};
use dreamvm_term::{ReprView, Term};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use crate::helpers::enumeration_pairs;
use crate::helpers::{as_map, badarg, badmap, map_repr};

// ---------------------------------------------------------------------------
// maps:keys/1
// ---------------------------------------------------------------------------

/// `maps:keys/1`: return all keys of `Map` as a list.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map. The keys come out in
/// the map's unspecified enumeration order, the same order `values/1`,
/// `to_list/1`, and the iterator use. Cost is proportional to the map size.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "keys", arity = 1, cost = "len(arg1) / 15")]
pub fn maps_keys(map: Term) -> Result<Term, Exception> {
    let pairs = enumeration_pairs(&map).ok_or_else(|| badmap(map.clone()))?;
    let mut list = Term::nil();
    for (k, _) in pairs.iter().rev() {
        list = Term::cons(k.clone(), list);
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "keys",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_keys_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_snapshot(call, args, YieldingMapSnapshotRole::Key)
}

// ---------------------------------------------------------------------------
// maps:values/1
// ---------------------------------------------------------------------------

/// `maps:values/1`: return all values of `Map` as a list.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map. Values follow the
/// same enumeration order `keys/1` reports, so `lists:zip(keys(M), values(M))`
/// equals `to_list(M)`. Cost is proportional to the map size.
#[cfg(not(feature = "term-heap-kernel-migration"))]
#[dreamvm_bif_macro::bif(module = "maps", name = "values", arity = 1, cost = "len(arg1) / 15")]
pub fn maps_values(map: Term) -> Result<Term, Exception> {
    let pairs = enumeration_pairs(&map).ok_or_else(|| badmap(map.clone()))?;
    let mut list = Term::nil();
    for (_, v) in pairs.iter().rev() {
        list = Term::cons(v.clone(), list);
    }
    Ok(list)
}

#[cfg(feature = "term-heap-kernel-migration")]
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "values",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
pub fn maps_values_selected<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    selected_map_snapshot(call, args, YieldingMapSnapshotRole::Value)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_snapshot<'call>(
    call: &mut NativeCall<'call>,
    args: BifArgs<'call>,
    role: YieldingMapSnapshotRole,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let terminal = args.with_term_ref(0, |map| match map.class() {
        Ok(LexicalTermClass::Map { .. }) => {
            Ok(dreamvm_bif_traits::NativeOutcome::YieldingBifStart(
                crate::snapshot::selected_map_snapshot_start(role),
            ))
        }
        Ok(_) => call.raise_badmap(map),
        Err(RegionSetTermProjectionRejection::Allocation) => call.raise(ExceptionSpec::SystemLimit),
        Err(
            RegionSetTermProjectionRejection::OwnerStorageMalformed
            | RegionSetTermProjectionRejection::TupleIndexOutOfBounds { .. }
            | RegionSetTermProjectionRejection::TraversalControlMismatch,
        ) => call.raise(ExceptionSpec::RustPanic),
    });
    match terminal {
        Ok(Ok(outcome)) => outcome,
        Ok(Err(failure)) => selected_map_snapshot_install_failure(call, failure),
        Err(BifArgAccessRejection::Projection(RegionSetTermProjectionRejection::Allocation)) => {
            selected_map_snapshot_exception(call, ExceptionSpec::SystemLimit)
        }
        Err(
            BifArgAccessRejection::OutOfRange { .. }
            | BifArgAccessRejection::Resident(_)
            | BifArgAccessRejection::Projection(_)
            | BifArgAccessRejection::BackendInvariant,
        ) => selected_map_snapshot_exception(call, ExceptionSpec::RustPanic),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_snapshot_install_failure<'call>(
    call: &mut NativeCall<'call>,
    failure: NativeCallInstallRejection,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    let exception = match failure {
        NativeCallInstallRejection::Allocation
        | NativeCallInstallRejection::Build(
            RegionSetTermBuildRejection::Allocation | RegionSetTermBuildRejection::Capacity,
        ) => ExceptionSpec::SystemLimit,
        NativeCallInstallRejection::ForeignCall
        | NativeCallInstallRejection::ArgumentOutOfRange
        | NativeCallInstallRejection::TerminalAlreadyInstalled
        | NativeCallInstallRejection::BackendInvariant
        | NativeCallInstallRejection::Build(_) => ExceptionSpec::RustPanic,
    };
    selected_map_snapshot_exception(call, exception)
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_map_snapshot_exception<'call>(
    call: &mut NativeCall<'call>,
    exception: ExceptionSpec,
) -> dreamvm_bif_traits::NativeOutcome<'call> {
    call.raise(exception)
        .expect("a rejected map snapshot terminal leaves the exception slot available")
}

// ---------------------------------------------------------------------------
// maps:iterator/1 -- OTP stdlib, line 1000
// ---------------------------------------------------------------------------

/// `maps:iterator/1`: create an iterator over `Map`.
///
/// Equivalent to `maps:iterator(Map, undefined)`. Returns `[0 | Map]`, the
/// canonical undefined-order iterator form. Small maps visit stored key order;
/// large maps visit the persistent HAMT's unspecified representation order.
///
/// Raises `error:{badmap, Map}` when `Map` is not a map.
#[dreamvm_bif_macro::bif(module = "maps", name = "iterator", arity = 1, cost = 2)]
pub fn maps_iterator_1(map: Term) -> Result<Term, Exception> {
    let _ = map_repr(&map).ok_or_else(|| badmap(map.clone()))?;
    // [0 | Map] -- improper list. Zero is the integer path for erts_internal:map_next.
    Ok(make_iterator(Term::int(0), map))
}

// ---------------------------------------------------------------------------
// maps:iterator/2 -- OTP stdlib, line 1055
// ---------------------------------------------------------------------------

/// `maps:iterator/2`: create an iterator over `Map` with a chosen `Order`.
///
/// `Order` selects the visit sequence:
///
/// - `undefined`: any order (same as `iterator/1`); returns `[0 | Map]`.
/// - `ordered`: ascending BEAM term order; returns `[Keys | Map]` where `Keys`
///   is the ascending key list.
/// - `reversed`: descending BEAM term order; returns `[RevKeys | Map]`.
/// - `Fun(A, B) -> boolean()`: custom ordering; returns `[SortedKeys | Map]`.
///   A fun `Order` is handled by the higher-order dispatch table, not this BIF.
///
/// The iterator term `[Keys | Map]` is observable from Erlang (a caller can
/// pattern-match it before calling `next/1`), so the ordered and reversed
/// forms materialise the key list rather than returning `[0 | Map]`.
///
/// Raises `error:badarg` when `Map` is not a map or `Order` is not one of the
/// values above. This differs from `iterator/1`, which raises `{badmap, Map}`:
/// every `iterator/2` clause guards on `is_map(Map)`, so a non-map falls
/// through to the final `badarg` clause.
///
/// When `Order` is a fun this pure-BIF form raises `badarg`; the interpreter
/// routes a fun `Order` to the higher-order table, which has a process context
/// to call the comparator.
#[dreamvm_bif_macro::bif(module = "maps", name = "iterator", arity = 2, cost = 3)]
pub fn maps_iterator_2(map: Term, order: Term) -> Result<Term, Exception> {
    // Non-map raises badarg rather than badmap: every OTP iterator/2 clause guards
    // on is_map(M), so a non-map falls to the final badarg clause.
    let _ = map_repr(&map).ok_or_else(badarg)?;

    match order.view() {
        // undefined: any order -- integer path.
        ReprView::Atom(a) if a.atom().as_str() == "undefined" => {
            Ok(make_iterator(Term::int(0), map))
        }
        // ordered: ascending BEAM term order -- `as_map`, not the enumeration
        // order, is the right source here. Return [Keys | Map].
        // Build the cons chain directly off the slice by reverse iteration
        // (no intermediate Vec), matching `keys/1`.
        ReprView::Atom(a) if a.atom().as_str() == "ordered" => {
            let pairs = as_map(&map).expect("map representation was validated");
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
            let pairs = as_map(&map).expect("map representation was validated");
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

/// `maps:next/1`: advance an iterator one step.
///
/// Accepts three iterator forms:
///
/// - `{K, V, Iter}`: an already-decoded triple, returned as-is.
/// - `[Path | Map]`: an improper-list iterator, dispatched to
///   `erts_internal:map_next(Path, Map, iterator)`.
/// - `none`: an exhausted iterator, returning `none`.
///
/// Raises `error:badarg` for any other argument.
#[dreamvm_bif_macro::bif(
    module = "maps",
    name = "next",
    arity = 1,
    cost = 1,
    charge_owner = "continuation"
)]
#[cfg(not(feature = "term-heap-kernel-migration"))]
pub fn maps_next(iter: Term) -> Result<NativeOutcome, Exception> {
    match iter.view() {
        // Already-decoded triple: return as-is.
        ReprView::Tuple(parts) if parts.len() == 3 => Ok(NativeOutcome::Return(iter.clone())),
        // Improper list [Path | Map] -- dispatch to map_next logic.
        ReprView::Cons(cell_h, cell_t) => {
            let path = cell_h.clone();
            let tail = cell_t;
            // Validate that the tail is a map.
            let _ = map_repr(tail).ok_or_else(Exception::badarg_no_interner)?;
            let iterator_mode_term = iterator_atom();
            // Reuse erts_internal::map_next logic: build the iterator chain.
            crate::erts_internal::bif_map_next_inner(path, tail.clone(), iterator_mode_term)
        }
        // Exhausted.
        ReprView::Atom(a) if a.atom().as_str() == "none" => Ok(NativeOutcome::Return(none_atom())),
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn none_atom() -> Term {
    Term::atom(Atom::from_utf8(b"none").expect("none is a valid atom"))
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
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

#[cfg(all(test, not(feature = "term-heap-kernel-migration")))]
mod tests {
    use super::*;
    use dreamvm_error::YieldingBifStep;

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
                _ => panic!("maps:next/1 never performs I/O or applies a fun"),
            }
        }
    }

    fn next(iter: Term) -> Result<Term, Exception> {
        complete(maps_next_inner(iter)?)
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
    fn iterator_1_validates_large_map_without_materialising_iteration_snapshot() {
        let map = map_from_int_pairs((0..100).map(|index| (index, index * 10)).collect());
        let iterator = maps_iterator_1_inner(map).unwrap();
        let ReprView::Cons(_, retained_map) = iterator.view() else {
            panic!("iterator/1 returns [0 | Map]")
        };
        assert!(matches!(
            retained_map.hamt_iteration_snapshot(),
            Some(dreamvm_term::HamtIterationSnapshot::Building(_))
        ));
    }

    #[test]
    fn iterator_2_undefined_validates_large_map_without_sorting_or_snapshotting() {
        let map = map_from_int_pairs((0..100).map(|index| (index, index * 10)).collect());
        let iterator = maps_iterator_2_inner(map, atom("undefined")).unwrap();
        let ReprView::Cons(_, retained_map) = iterator.view() else {
            panic!("iterator/2 undefined returns [0 | Map]")
        };
        assert!(matches!(
            retained_map.hamt_iteration_snapshot(),
            Some(dreamvm_term::HamtIterationSnapshot::Building(_))
        ));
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
    fn iterator_2_ordered_uses_lexical_atom_order_not_registry_order() {
        // Pinned OTP 29.0.5 returns the `aaa` key before `zzz` after the names
        // are interned in the opposite order. `maps:iterator/2` implements this
        // with `erts_internal:cmp_term`, not the flat-map storage comparator.
        let zed = atom("zzz_ordered_iterator_atom_key");
        let ann = atom("aaa_ordered_iterator_atom_key");
        let ReprView::Atom(zed_atom) = zed.view() else {
            unreachable!("atom helper constructs an atom")
        };
        let ReprView::Atom(ann_atom) = ann.view() else {
            unreachable!("atom helper constructs an atom")
        };
        assert!(
            zed_atom.index() < ann_atom.index(),
            "reverse interning must make registry and lexical order disagree"
        );

        let m = map_of(vec![(zed.clone(), int(1)), (ann.clone(), int(2))]);
        let r = maps_iterator_2_inner(m, atom("ordered")).unwrap();
        let ReprView::Cons(path, _) = r.view() else {
            panic!("expected ordered iterator")
        };
        let keys = crate::helpers::list_to_vec(path).expect("path must be a proper list");
        assert_eq!(keys, vec![ann, zed]);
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
        let r = next(atom("none")).unwrap();
        assert!(matches!(r.view(), ReprView::Atom(a) if a.atom().as_str() == "none"));
    }

    #[test]
    fn next_on_already_decoded_triple_returns_it() {
        let triple = Term::tuple(vec![int(1), int(2), atom("none")]);
        let r = next(triple.clone()).unwrap();
        assert_eq!(r, triple);
    }

    #[test]
    fn next_on_integer_path_iterator_returns_first_entry() {
        let m = map_from_int_pairs(vec![(1, 10), (2, 20)]);
        let iter = maps_iterator_1_inner(m).unwrap();
        let r = next(iter).unwrap();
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
        let r = next(iter).unwrap();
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
            let stepped = next(iter).unwrap();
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
