//! Higher-order `maps:*` BIFs (v0.4 A4).
//!
//! These BIFs take a `Fun` term as an argument and call it via
//! `BifProcess::apply_fun`. Each is generic over `P: BifProcess` (so it can
//! name `P::Ctx<'_>`) and registered by metadata in `HO_BIF_REGISTRY`;
//! `HoBifTable::dispatch::<P>` maps the index to the matching function.
//!
//! ## OTP sources (`lib/stdlib/src/maps.erl`)
//!
//! - `map/2`:       line 926  `map(Fun, Map) when is_map(Map), ...`
//! - `filter/2`:    line 700 (filter only; filtermap uses a sub-function)
//! - `fold/3`:      line 881  `fold(Fun, Init, Map) when is_map(Map), ...`
//! - `foreach/2`:   line 830  `foreach(Fun, Map) when is_map(Map), ...`
//! - `filtermap/2`: line 778  `filtermap(Fun, Map) when is_map(Map), ...`
//!
//! ## Notes
//!
//! - All 5 BIFs operate directly on `Repr::Map` pairs (sorted Vec). They
//!   raise `{badmap, Arg}` if the map argument is not a map, matching OTP.
//! - `iterator/1`, `iterator/2`, and `next/1` are deferred: they require
//!   the internal BEAM iterator protocol (`erts_internal:map_next`) which
//!   has no layer-6 equivalent. The interp returns `undef` for those MFAs.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::Exception;
use dreamvm_term::{Repr, Term};

use crate::helpers::{as_map, badkey, badmap, make_map_sorted, map_put};

/// Reborrow `Option<&mut C>` for one more iteration of a HO BIF loop.
#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

// ---------------------------------------------------------------------------
// maps:map/2
// ---------------------------------------------------------------------------

/// `maps:map/2` -- apply `Fun(Key, Value)` to each association.
///
/// OTP: `lib/stdlib/src/maps.erl` line 926:
/// `map(Fun, Map) when is_map(Map), is_function(Fun, 2) -> maps:from_list(map_1(...))`.
/// The fun is called as `Fun(Key, Value1)` and must return `Value2`.
/// Returns a new map with the same keys but transformed values.
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Fun`.
pub fn maps_map_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let map = &args[1];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let mut new_pairs = Vec::with_capacity(pairs.len());
    for (k, v) in pairs {
        process.charge_reductions(1);
        let new_v = process.apply_fun(fun_term, &[k.clone(), v.clone()], reborrow_ctx(&mut ctx))?;
        new_pairs.push((k.clone(), new_v));
    }
    // Keys are unchanged and already sorted; new_pairs is sorted.
    Ok(make_map_sorted(new_pairs))
}

// ---------------------------------------------------------------------------
// maps:filter/2
// ---------------------------------------------------------------------------

/// `maps:filter/2` -- return a map with only the associations for which `Pred` returns `true`.
///
/// OTP: `lib/stdlib/src/maps.erl` line 700 (filter/2 spec):
/// `filter(Pred, MapOrIter) -> Map`. The `Pred` fun is called as
/// `Pred(Key, Value)` and must return a boolean.
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Pred`.
pub fn maps_filter_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let map = &args[1];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let mut new_pairs = Vec::new();
    for (k, v) in pairs {
        process.charge_reductions(1);
        let result =
            process.apply_fun(fun_term, &[k.clone(), v.clone()], reborrow_ctx(&mut ctx))?;
        if is_true(&result) {
            new_pairs.push((k.clone(), v.clone()));
        }
    }
    Ok(make_map_sorted(new_pairs))
}

// ---------------------------------------------------------------------------
// maps:fold/3
// ---------------------------------------------------------------------------

/// `maps:fold/3` -- fold over the map's associations.
///
/// OTP: `lib/stdlib/src/maps.erl` line 881:
/// `fold(Fun, Init, Map) when is_map(Map), is_function(Fun, 3) -> fold_1(...)`.
/// The fun is called as `Fun(Key, Value, AccIn)` and must return `AccOut`.
/// Returns the final accumulator.
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Fun`.
pub fn maps_fold_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let fun_term = &args[0];
    let mut acc = args[1].clone();
    let map = &args[2];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    for (k, v) in pairs {
        process.charge_reductions(1);
        acc = process.apply_fun(
            fun_term,
            &[k.clone(), v.clone(), acc],
            reborrow_ctx(&mut ctx),
        )?;
    }
    Ok(acc)
}

// ---------------------------------------------------------------------------
// maps:foreach/2
// ---------------------------------------------------------------------------

/// `maps:foreach/2` -- apply `Fun(Key, Value)` to each association for side effects.
///
/// OTP: `lib/stdlib/src/maps.erl` line 830:
/// `foreach(Fun, Map) when is_map(Map), is_function(Fun, 2) -> foreach_1(...)`.
/// Returns `ok`. Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Fun`.
pub fn maps_foreach_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let map = &args[1];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    for (k, v) in pairs {
        process.charge_reductions(1);
        process.apply_fun(fun_term, &[k.clone(), v.clone()], reborrow_ctx(&mut ctx))?;
    }
    Ok(ok_term())
}

// ---------------------------------------------------------------------------
// maps:filtermap/2
// ---------------------------------------------------------------------------

/// `maps:filtermap/2` -- filter + transform in one pass.
///
/// OTP: `lib/stdlib/src/maps.erl` line 778:
/// `filtermap(Fun, Map) when is_map(Map), is_function(Fun, 2) -> ...`.
/// The fun is called as `Fun(Key, Value)` and must return:
/// - `false` -- exclude the entry.
/// - `true` -- include with the original value.
/// - `{true, NewValue}` -- include with `NewValue`.
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Fun`.
pub fn maps_filtermap_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let fun_term = &args[0];
    let map = &args[1];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let mut new_pairs = Vec::new();
    let true_atom = cached_true_atom();
    for (k, v) in pairs {
        process.charge_reductions(1);
        let result =
            process.apply_fun(fun_term, &[k.clone(), v.clone()], reborrow_ctx(&mut ctx))?;
        match &result.0 {
            // false: exclude
            Repr::Atom(idx) if idx.atom() != &true_atom => {
                // atom but not 'true' -- treat as false (includes 'false')
            }
            // true: include with original value
            Repr::Atom(_) => {
                new_pairs.push((k.clone(), v.clone()));
            }
            // {true, NewValue}: include with new value
            Repr::Tuple(tuple) if tuple.len() == 2 => {
                match &tuple[0].0 {
                    Repr::Atom(idx) if idx.atom() == &true_atom => {
                        new_pairs.push((k.clone(), tuple[1].clone()));
                    }
                    _ => {
                        // Not {true, _} -- treat as false.
                    }
                }
            }
            _ => {
                // Any other return value: treat as false (OTP does not raise here
                // for non-boolean returns in the filter case, just excludes).
            }
        }
    }
    Ok(make_map_sorted(new_pairs))
}

// ---------------------------------------------------------------------------
// maps:update_with/3
// ---------------------------------------------------------------------------

/// `maps:update_with/3` -- replace the value at `Key` with `Fun(OldValue)`.
///
/// OTP: `lib/stdlib/src/maps.erl` line 629:
/// ```erlang
/// update_with(Key, Fun, Map) when is_function(Fun, 1), is_map(Map) ->
///     case Map of
///         #{Key := Value} -> Map#{Key := Fun(Value)};
///         #{} -> error({badkey,Key}, [Key,Fun,Map])
///     end;
/// ```
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Raises `error:{badkey, Key}` if `Key` is not present.
/// Propagates exceptions raised by `Fun`.
///
/// (Supervisor's `set_pid/3` uses this BIF on each restart to update the
/// child's pid in the children map; G1f surfaced its absence.)
pub fn maps_update_with_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let key = &args[0];
    let fun_term = &args[1];
    let map = &args[2];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let old_value = match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => pairs[idx].1.clone(),
        Err(_) => return Err(badkey(key.clone())),
    };
    process.charge_reductions(1);
    let new_value = process.apply_fun(fun_term, &[old_value], reborrow_ctx(&mut ctx))?;
    let new_pairs = map_put(pairs.clone(), key.clone(), new_value);
    Ok(make_map_sorted(new_pairs))
}

// ---------------------------------------------------------------------------
// maps:update_with/4
// ---------------------------------------------------------------------------

/// `maps:update_with/4` -- replace the value at `Key` with `Fun(OldValue)`,
/// or insert `Init` if `Key` is not present.
///
/// OTP: `lib/stdlib/src/maps.erl` line 659:
/// ```erlang
/// update_with(Key, Fun, Init, Map) when is_function(Fun, 1), is_map(Map) ->
///     case Map of
///         #{Key := Value} -> Map#{Key := Fun(Value)};
///         #{} -> Map#{Key => Init}
///     end;
/// ```
///
/// Raises `error:{badmap, Map}` if `Map` is not a map.
/// Propagates exceptions raised by `Fun`.
pub fn maps_update_with_4_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 4);
    let key = &args[0];
    let fun_term = &args[1];
    let init = &args[2];
    let map = &args[3];
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let new_value = match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => {
            let old_value = pairs[idx].1.clone();
            process.charge_reductions(1);
            process.apply_fun(fun_term, &[old_value], reborrow_ctx(&mut ctx))?
        }
        Err(_) => init.clone(),
    };
    let new_pairs = map_put(pairs.clone(), key.clone(), new_value);
    Ok(make_map_sorted(new_pairs))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Returns `true` iff `t` is the atom `true`.
#[inline]
fn is_true(t: &Term) -> bool {
    let true_atom = cached_true_atom();
    match &t.0 {
        Repr::Atom(idx) => idx.atom() == &true_atom,
        _ => false,
    }
}

/// Cache the `true` atom to avoid repeated allocation.
fn cached_true_atom() -> erly_symbols::Atom {
    static TRUE_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    TRUE_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"true").expect("valid ASCII atom"))
        .clone()
}

/// Returns the atom `ok` as a Term.
#[inline]
fn ok_term() -> Term {
    static OK_ATOM: OnceLock<erly_symbols::Atom> = OnceLock::new();
    let atom = OK_ATOM
        .get_or_init(|| erly_symbols::Atom::from_utf8(b"ok").expect("valid ASCII atom"))
        .clone();
    Term::atom(atom)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    // -----------------------------------------------------------------------
    // Stub BifProcess for unit testing (no interpreter needed).
    //
    // Maps HO BIFs call Fun(Key, Value) or Fun(Key, Value, Acc). The stub
    // dispatches on fun_term:
    //   Int(0) -- (k, v) -> v          (identity on value; returns second arg)
    //   Int(1) -- always returns true
    //   Int(2) -- always returns false
    //   Int(3) -- (k, v) -> v * 2      (double the integer value)
    //   Int(4) -- (k, v, acc) -> acc + v (fold-add on value)
    //   Int(5) -- (k, v) -> {true, v*2}  (filtermap: double-and-keep)
    // -----------------------------------------------------------------------

    struct StubProcess;

    impl BifProcess for StubProcess {
        type Ctx<'a> = ();
        fn set_exception(&mut self, _exc: Exception) {}
        fn charge_reductions(&mut self, _cost: u32) {}

        fn apply_fun(
            &mut self,
            fun_term: &Term,
            args: &[Term],
            _ctx: Option<&mut ()>,
        ) -> Result<Term, Exception> {
            match &fun_term.0 {
                // identity on value (returns second arg)
                Repr::Int(0) => Ok(args[1].clone()),
                // always true
                Repr::Int(1) => Ok(true_term()),
                // always false
                Repr::Int(2) => Ok(false_term()),
                // double the integer value (second arg)
                Repr::Int(3) => match &args[1].0 {
                    Repr::Int(v) => Ok(Term(Repr::Int(v * 2))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // fold-add: acc + value (args[2] = acc, args[1] = value)
                Repr::Int(4) => match (&args[1].0, &args[2].0) {
                    (Repr::Int(v), Repr::Int(acc)) => Ok(Term(Repr::Int(v + acc))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // filtermap: {true, value*2} for double-and-keep
                Repr::Int(5) => match &args[1].0 {
                    Repr::Int(v) => {
                        let true_a = cached_true_atom();
                        Ok(Term(Repr::Tuple(vec![
                            Term::atom(true_a),
                            Term(Repr::Int(v * 2)),
                        ])))
                    }
                    _ => Err(Exception::badarg_no_interner()),
                },
                // arity-1 fun: (V) -> V + 100 (used by update_with tests)
                Repr::Int(6) => match &args[0].0 {
                    Repr::Int(v) => Ok(Term(Repr::Int(v + 100))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    fn true_term() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"true").unwrap())
    }

    fn false_term() -> Term {
        Term::atom(erly_symbols::Atom::from_utf8(b"false").unwrap())
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn make_map(pairs: Vec<(Term, Term)>) -> Term {
        let mut sorted = pairs;
        sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
        make_map_sorted(sorted)
    }

    #[test]
    fn maps_map_doubles_values() {
        // maps:map(fun(_, V) -> V * 2 end, #{a => 1, b => 2}) = #{a => 2, b => 4}
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let input = make_map(vec![(a.clone(), int(1)), (b.clone(), int(2))]);
        let expected = make_map(vec![(a.clone(), int(2)), (b.clone(), int(4))]);
        let result = maps_map_ho(&mut proc, None, &[int(3), input]).unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn maps_map_empty_map_returns_empty() {
        let mut proc = StubProcess;
        let input = make_map(vec![]);
        let result = maps_map_ho(&mut proc, None, &[int(3), input]).unwrap();
        assert_eq!(result, make_map(vec![]));
    }

    #[test]
    fn maps_filter_keeps_all_when_always_true() {
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let result = maps_filter_ho(&mut proc, None, &[int(1), input.clone()]).unwrap();
        assert_eq!(result, input);
    }

    #[test]
    fn maps_filter_drops_all_when_always_false() {
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let result = maps_filter_ho(&mut proc, None, &[int(2), input]).unwrap();
        assert_eq!(result, make_map(vec![]));
    }

    #[test]
    fn maps_fold_sums_values() {
        // maps:fold(fun(_, V, Acc) -> Acc + V end, 0, #{a => 1, b => 2}) = 3
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let input = make_map(vec![(a.clone(), int(1)), (b.clone(), int(2))]);
        let result = maps_fold_ho(&mut proc, None, &[int(4), int(0), input]).unwrap();
        assert_eq!(result, int(3));
    }

    #[test]
    fn maps_foreach_returns_ok() {
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let result = maps_foreach_ho(&mut proc, None, &[int(0), input]).unwrap();
        assert_eq!(result, ok_term());
    }

    #[test]
    fn maps_filtermap_doubles_and_keeps() {
        // maps:filtermap(fun(_, V) -> {true, V*2} end, #{a => 1, b => 2}) = #{a => 2, b => 4}
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let input = make_map(vec![(a.clone(), int(1)), (b.clone(), int(2))]);
        let expected = make_map(vec![(a.clone(), int(2)), (b.clone(), int(4))]);
        let result = maps_filtermap_ho(&mut proc, None, &[int(5), input]).unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn maps_filtermap_drops_all_when_false() {
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let result = maps_filtermap_ho(&mut proc, None, &[int(2), input]).unwrap();
        assert_eq!(result, make_map(vec![]));
    }

    #[test]
    fn maps_map_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let not_a_map = int(42);
        let result = maps_map_ho(&mut proc, None, &[int(3), not_a_map]);
        assert!(result.is_err(), "must raise on non-map");
    }

    // -----------------------------------------------------------------------
    // update_with/3
    // -----------------------------------------------------------------------

    #[test]
    fn maps_update_with_3_replaces_existing_key() {
        // maps:update_with(a, fun(V) -> V + 100 end, #{a => 1, b => 2}) = #{a => 101, b => 2}
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let input = make_map(vec![(a.clone(), int(1)), (b.clone(), int(2))]);
        let expected = make_map(vec![(a.clone(), int(101)), (b.clone(), int(2))]);
        let result = maps_update_with_3_ho(&mut proc, None, &[a, int(6), input]).unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn maps_update_with_3_raises_badkey_when_missing() {
        let mut proc = StubProcess;
        let missing = Term::atom(erly_symbols::Atom::from_utf8(b"missing").unwrap());
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a, int(1))]);
        let result = maps_update_with_3_ho(&mut proc, None, &[missing, int(6), input]);
        assert!(result.is_err(), "must raise badkey when key absent");
    }

    #[test]
    fn maps_update_with_3_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let key = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let result = maps_update_with_3_ho(&mut proc, None, &[key, int(6), int(42)]);
        assert!(result.is_err(), "must raise badmap on non-map");
    }

    // -----------------------------------------------------------------------
    // update_with/4
    // -----------------------------------------------------------------------

    #[test]
    fn maps_update_with_4_replaces_existing_key() {
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let expected = make_map(vec![(a.clone(), int(101))]);
        let result = maps_update_with_4_ho(&mut proc, None, &[a, int(6), int(999), input]).unwrap();
        assert_eq!(result, expected);
    }

    #[test]
    fn maps_update_with_4_inserts_init_when_missing() {
        // Key absent -> insert Init unchanged (no fun call).
        let mut proc = StubProcess;
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let missing = Term::atom(erly_symbols::Atom::from_utf8(b"new").unwrap());
        let input = make_map(vec![(a.clone(), int(1))]);
        let expected = make_map(vec![(a, int(1)), (missing.clone(), int(42))]);
        let result =
            maps_update_with_4_ho(&mut proc, None, &[missing, int(6), int(42), input]).unwrap();
        assert_eq!(result, expected);
    }
}
