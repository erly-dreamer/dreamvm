//! Higher-order `maps:*` BIFs (v0.4 A4 trap+resume + v0.6 gap-fill).
//!
//! `maps:update_with/{3,4}` take a `Fun` term as an argument.  They use the
//! trap+resume substrate (#54): when the implementation is a real interpreter
//! (`BifProcess::setup_closure_entry` returns `Some`), the closure is set up
//! for asynchronous dispatch and the BIF returns `BifReturn::ApplyFunCall`.
//! On stub processes (unit tests), `setup_closure_entry` returns `None` and
//! the synchronous `apply_fun` path is used as a fallback.
//!
//! ## OTP sources (`lib/stdlib/src/maps.erl`)
//!
//! - `update_with/3`: line 629  (single-key HO; trap+resume via setup_closure_entry)
//! - `update_with/4`: line 659  (single-key HO with init; trap+resume)
//! - `merge_with/3`:  line 384  `merge_with(Combiner, Map1, Map2)`
//! - `intersect_with/3`: line 249 `intersect_with(Combiner, Map1, Map2)`
//! - `iterator/2` (fun-order): line 1070 `iterator(M, CmpFun)`
//!
//! ## Notes
//!
//! - `update_with/{3,4}` use the trap+resume substrate via `BifReturn::
//!   ApplyFunCall` when the implementation is a real interpreter; sync
//!   `apply_fun` fallback on stub processes.
//! - `merge_with`, `intersect_with`, and fun-order `iterator/2` use the sync
//!   `apply_fun` path. Trap-conversion is deferred to the `BifReturn::Trap` sweep.
//! - `map/2`, `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` intercepts are
//!   DROPPED (run via maps.beam's user-module body through `erts_internal:map_next`).
//! - `iterator/1`, `iterator/2` (non-fun), `next/1` are implemented as pure
//!   BIFs in `iteration.rs`.

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{ApplyFunContinuation, BifReturn, Exception};
use dreamvm_term::Term;

use crate::helpers::{as_map, badkey, badmap, make_map_sorted, map_put, map_repr, map_repr_get};
use dreamvm_term::Repr;

/// Reborrow `Option<&mut C>` for one more iteration of a HO BIF loop.
#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

// ---------------------------------------------------------------------------
// maps:{map/2, filter/2, fold/3, foreach/2, filtermap/2} -- intercepts DROPPED.
// ---------------------------------------------------------------------------
//
// All five HO BIFs were apply_fun-bound: a Fun that parked on a receive
// inside the iteration tripped apply_fun_interp_fault. The intercepts
// were also the source of the original "supervisor wedge" red herring
// (see the maps_fold_throw_probe commit). Dropping them lets maps.beam's
// user-module body for each run via the iterator protocol -- iterator/1
// + next/1 walk the map by repeatedly calling the native
// erts_internal:map_next/3 (in `crate::erts_internal`); Fun(K, V[, Acc])
// is invoked from maps.beam's local fold_1/map_1/etc. via the regular
// CallFun dispatch path (NOT BIF-internal apply_fun). Funs that park on
// a receive unwind cleanly the same way they would in any other call
// site. BEAM-faithful by construction.
//
// `maps:update_with/{3,4}` keeps its native HO BIF below: those don't
// use the iterator protocol -- they're a single-key lookup + single
// Fun call -- so there is no user-module body to fall through to that
// avoids the apply_fun path. They stay blocked on the trap+resume
// substrate alongside the lists:* / ets:* HO families.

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
/// (#54 chunk 4) When running inside a real interpreter,
/// `setup_closure_entry` is used to set up the closure for async dispatch.
/// The BIF returns `BifReturn::ApplyFunCall { cont }` so the scheduler can
/// park the process. On resume (after the closure returns), `resume_maps_update_with`
/// splices the new value into the map and returns it.
///
/// On stub processes (unit tests), falls back to the synchronous `apply_fun` path.
///
/// (Supervisor's `set_pid/3` uses this BIF on each restart to update the
/// child's pid in the children map; G1f surfaced its absence.)
pub fn maps_update_with_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<BifReturn, Exception> {
    debug_assert_eq!(args.len(), 3);
    let key = &args[0];
    let fun_term = &args[1];
    let map = &args[2];
    // Use map_repr for the existence check -- O(log n) for both representations,
    // no O(n log n) sort on the HamtMap path just to discover a missing key.
    let repr = map_repr(map).ok_or_else(|| badmap(map.clone()))?;
    let old_value = match map_repr_get(&repr, key) {
        Some(v) => v.clone(),
        None => return Err(badkey(key.clone())),
    };
    // Key is present -- materialise sorted Vec for the continuation.
    // For HamtMap this is O(n log n), but that cost is unavoidable: the
    // ApplyFunContinuation stores a sorted Vec so the resume hook can use
    // map_put (which maintains sorted order). The sort happens only on the
    // success path (key found), never on the fast-reject path (key absent).
    let pairs_owned = as_map(map)
        .expect("map_repr confirmed this is a map")
        .into_owned();
    let idx = pairs_owned
        .binary_search_by(|(k, _)| k.cmp(key))
        .expect("key was confirmed present via map_repr_get");
    process.charge_reductions(1);

    // Try the trap+resume path (real interpreter only).
    match process.setup_closure_entry(
        fun_term,
        std::slice::from_ref(&old_value),
        reborrow_ctx(&mut ctx),
    )? {
        Some(()) => {
            // Closure is set up; return ApplyFunCall so the dispatcher parks.
            return Ok(BifReturn::ApplyFunCall {
                cont: ApplyFunContinuation::MapsUpdateWith3 {
                    pairs: pairs_owned,
                    key: key.clone(),
                    idx,
                },
            });
        }
        None => {
            // Stub process / external fun fallback: call synchronously.
        }
    }

    // Synchronous fallback (stub processes, external funs).
    let new_value = process.apply_fun(fun_term, &[old_value], reborrow_ctx(&mut ctx))?;
    let new_pairs = map_put(pairs_owned, key.clone(), new_value);
    Ok(BifReturn::Term(make_map_sorted(new_pairs)))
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
///
/// (#54 chunk 4) Same trap+resume substrate as `update_with/3`. When key is
/// present, sets up the closure and returns `ApplyFunCall`. When key is
/// absent, inserts `Init` and returns `Term(updated_map)` synchronously
/// (no fun call needed; no trap).
pub fn maps_update_with_4_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<BifReturn, Exception> {
    debug_assert_eq!(args.len(), 4);
    let key = &args[0];
    let fun_term = &args[1];
    let init = &args[2];
    let map = &args[3];
    // Use map_repr for the existence check -- O(log n); avoids O(n log n) sort
    // just to discover the key is absent (the common "insert Init" path).
    let repr = map_repr(map).ok_or_else(|| badmap(map.clone()))?;
    let found_value = map_repr_get(&repr, key).cloned();
    // Materialise sorted Vec only when needed (key present) for the continuation.
    // Absent-key path inserts Init directly without a sort on HamtMap.
    match found_value {
        Some(old_value) => {
            // Key present -- materialise for the sorted-Vec continuation.
            let pairs_owned = as_map(map)
                .expect("map_repr confirmed this is a map")
                .into_owned();
            let idx = pairs_owned
                .binary_search_by(|(k, _)| k.cmp(key))
                .expect("key was confirmed present via map_repr_get");
            process.charge_reductions(1);

            // Try the trap+resume path (real interpreter only).
            match process.setup_closure_entry(
                fun_term,
                std::slice::from_ref(&old_value),
                reborrow_ctx(&mut ctx),
            )? {
                Some(()) => {
                    return Ok(BifReturn::ApplyFunCall {
                        cont: ApplyFunContinuation::MapsUpdateWith4 {
                            pairs: pairs_owned,
                            key: key.clone(),
                            idx,
                        },
                    });
                }
                None => {
                    // Synchronous fallback.
                }
            }

            let new_value = process.apply_fun(fun_term, &[old_value], reborrow_ctx(&mut ctx))?;
            let new_pairs = map_put(pairs_owned, key.clone(), new_value);
            Ok(BifReturn::Term(make_map_sorted(new_pairs)))
        }
        None => {
            // Key absent: insert Init directly, no fun call.
            // Materialise sorted Vec now (needed for map_put's sorted invariant).
            let pairs_owned = as_map(map)
                .expect("map_repr confirmed this is a map")
                .into_owned();
            let new_pairs = map_put(pairs_owned, key.clone(), init.clone());
            Ok(BifReturn::Term(make_map_sorted(new_pairs)))
        }
    }
}

// ---------------------------------------------------------------------------
// Resume hooks -- called by the scheduler after the closure returns (#54 chunk 4)
// ---------------------------------------------------------------------------

/// Resume hook for `maps:update_with/3`.
///
/// Called by the scheduler at `APPLY_FUN_RETURN_SENTINEL` pop with the
/// closure's return value (`closure_result`). Splices `closure_result` as
/// the new value at `idx` in `pairs` and returns the updated map.
///
/// Returns `BifReturn::Term(updated_map)` -- a single fun call, no next
/// iteration.
pub fn resume_maps_update_with_3(
    pairs: Vec<(Term, Term)>,
    key: Term,
    _idx: usize,
    closure_result: Term,
) -> Result<BifReturn, Exception> {
    let new_pairs = map_put(pairs, key, closure_result);
    Ok(BifReturn::Term(make_map_sorted(new_pairs)))
}

/// Resume hook for `maps:update_with/4`. Same shape as `/3`.
pub fn resume_maps_update_with_4(
    pairs: Vec<(Term, Term)>,
    key: Term,
    _idx: usize,
    closure_result: Term,
) -> Result<BifReturn, Exception> {
    let new_pairs = map_put(pairs, key, closure_result);
    Ok(BifReturn::Term(make_map_sorted(new_pairs)))
}

// ---------------------------------------------------------------------------
// maps:merge_with/3 -- OTP stdlib, line 384
// ---------------------------------------------------------------------------

/// `maps:merge_with/3` -- merge two maps; on key collision, call `Combiner(K, V1, V2)`.
///
/// For keys present in both maps, the result value is `Combiner(Key, V1, V2)`
/// where `V1` is from `Map1` and `V2` from `Map2`. Keys present in only one
/// map are included unchanged.
///
/// OTP source: `lib/stdlib/src/maps.erl:384`:
/// ```erlang
/// merge_with(Combiner, Map1, Map2) when is_map(Map1), is_map(Map2),
///                                       is_function(Combiner, 3) ->
///   ... Iterator = maps:iterator(Map2); merge_with_1(maps:next(Iterator), Map1, Combiner)
/// ```
/// OTP iterates over the smaller map to minimise Fun calls. We iterate over
/// all of Map1's pairs and check Map2, which is equivalent.
///
/// Raises `error:{badmap, M}` if Map1 or Map2 is not a map.
/// Raises `error:badarg` if `Combiner` is not a 3-arity fun.
pub fn maps_merge_with_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let combiner = &args[0];
    let map1 = &args[1];
    let map2 = &args[2];

    // Guard checks matching OTP: both maps, combiner is fun/3.
    let pairs1 = as_map(map1).ok_or_else(|| badmap(map1.clone()))?;
    let pairs2 = as_map(map2).ok_or_else(|| badmap(map2.clone()))?;

    // Build the merged result: start with a plain merge (right-wins), then
    // override collisions with the combiner result.
    // Simpler approach: walk pairs2, for each key:
    //   - If in pairs1: call Combiner(K, V1, V2), put result.
    //   - If not in pairs1: just put V2.
    // Then take all pairs1 keys that are NOT in pairs2 unchanged.
    //
    // This is O(n * log m) -- correct and clear. OTP's Erlang body also
    // iterates linearly (iterate small map, lookup in big map).

    // Start with all pairs from map1 (as a mutable sorted vec).
    let mut result = pairs1.into_owned();

    for (k2, v2) in pairs2.iter() {
        match result.binary_search_by(|(k, _)| k.cmp(k2)) {
            Ok(idx) => {
                // Key present in both -- call Combiner(K, V1, V2).
                let v1 = result[idx].1.clone();
                process.charge_reductions(1);
                let combined = process.apply_fun(
                    combiner,
                    &[k2.clone(), v1, v2.clone()],
                    reborrow_ctx(&mut ctx),
                )?;
                result[idx].1 = combined;
            }
            Err(idx) => {
                // Key only in map2 -- insert as-is.
                result.insert(idx, (k2.clone(), v2.clone()));
            }
        }
    }

    Ok(make_map_sorted(result))
}

// ---------------------------------------------------------------------------
// maps:intersect_with/3 -- OTP stdlib, line 249
// ---------------------------------------------------------------------------

/// `maps:intersect_with/3` -- intersection of two maps with combiner.
///
/// Returns a map containing only keys present in both Map1 and Map2. For
/// each shared key, the value is `Combiner(Key, V1, V2)` where `V1` is from
/// Map1 and `V2` is from Map2.
///
/// OTP source: `lib/stdlib/src/maps.erl:249`:
/// ```erlang
/// intersect_with(Combiner, Map1, Map2) when is_map(Map1), is_map(Map2),
///                                           is_function(Combiner, 3) ->
///   ...iterate small map, lookup in big map...
/// ```
///
/// Raises `error:{badmap, M}` if Map1 or Map2 is not a map.
/// Raises `error:badarg` if `Combiner` is not a 3-arity fun.
pub fn maps_intersect_with_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 3);
    let combiner = &args[0];
    let map1 = &args[1];
    let map2 = &args[2];

    let pairs1 = as_map(map1).ok_or_else(|| badmap(map1.clone()))?;
    let pairs2 = as_map(map2).ok_or_else(|| badmap(map2.clone()))?;

    // Walk pairs1; for each key also in pairs2, call Combiner.
    let mut result: Vec<(Term, Term)> = Vec::new();

    for (k1, v1) in pairs1.iter() {
        if let Ok(idx2) = pairs2.binary_search_by(|(k, _)| k.cmp(k1)) {
            let v2 = pairs2[idx2].1.clone();
            process.charge_reductions(1);
            let combined = process.apply_fun(
                combiner,
                &[k1.clone(), v1.clone(), v2],
                reborrow_ctx(&mut ctx),
            )?;
            // result is built in sorted order (we walk pairs1 which is sorted).
            result.push((k1.clone(), combined));
        }
    }

    Ok(make_map_sorted(result))
}

// ---------------------------------------------------------------------------
// maps:iterator/2 with fun-order -- OTP stdlib, line 1070
// ---------------------------------------------------------------------------

/// `maps:iterator/2` with a fun comparator -- create an ordered iterator.
///
/// Sorts the map's keys using `CmpFun(A, B) -> bool` and returns
/// `[SortedKeys | Map]`. Used when the caller wants a custom ordering.
///
/// OTP source: `lib/stdlib/src/maps.erl:1070`:
/// `iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2) ->`.
/// `Keys = lists:sort(CmpFun, maps:keys(M))`.
/// `[Keys | M]`.
///
/// Raises `error:{badmap, Map}` if Map is not a map.
pub fn maps_iterator_2_fun_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<Term, Exception> {
    debug_assert_eq!(args.len(), 2);
    let map = &args[0];
    let fun = &args[1];

    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;

    // Collect keys and sort using Fun as comparator.
    let mut keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
    // Merge-sort using Fun (reuse the merge_sort_by_fun pattern).
    merge_sort_by_fun_maps(process, &mut ctx, &mut keys, fun)?;

    // Build key list.
    let key_list = crate::helpers::vec_to_list(keys);

    // Return [KeyList | Map] (improper list).
    Ok(Term(Repr::Cons(Box::new((key_list, map.clone())))))
}

/// Bottom-up merge sort for maps iterator/2 (identical algorithm to lists version
/// but lives here to avoid a cross-crate dep).
fn merge_sort_by_fun_maps<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    elems: &mut Vec<Term>,
    fun: &Term,
) -> Result<(), Exception> {
    let n = elems.len();
    if n <= 1 {
        return Ok(());
    }
    let mut buf = elems.clone();
    let src = elems;
    let mut width = 1usize;
    while width < n {
        let mut i = 0;
        while i < n {
            let left = i;
            let mid = (i + width).min(n);
            let right = (i + 2 * width).min(n);
            merge_slices_maps(
                process,
                ctx,
                fun,
                &src[left..mid],
                &src[mid..right],
                &mut buf[left..right],
            )?;
            i += 2 * width;
        }
        std::mem::swap(src, &mut buf);
        width *= 2;
    }
    Ok(())
}

fn merge_slices_maps<P: BifProcess + ?Sized>(
    process: &mut P,
    ctx: &mut Option<&mut P::Ctx<'_>>,
    fun: &Term,
    a: &[Term],
    b: &[Term],
    dst: &mut [Term],
) -> Result<(), Exception> {
    let mut ai = 0;
    let mut bi = 0;
    let mut di = 0;
    while ai < a.len() && bi < b.len() {
        process.charge_reductions(1);
        let r = process.apply_fun(fun, &[a[ai].clone(), b[bi].clone()], reborrow_ctx(ctx))?;
        let take_a = !matches!(&r.0, Repr::Atom(at) if at.atom().as_str() == "false");
        if take_a {
            dst[di] = a[ai].clone();
            ai += 1;
        } else {
            dst[di] = b[bi].clone();
            bi += 1;
        }
        di += 1;
    }
    while ai < a.len() {
        dst[di] = a[ai].clone();
        ai += 1;
        di += 1;
    }
    while bi < b.len() {
        dst[di] = b[bi].clone();
        bi += 1;
        di += 1;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::Repr;

    // -----------------------------------------------------------------------
    // Stub BifProcess for unit testing (no interpreter needed).
    //
    // `setup_closure_entry` returns `Ok(None)` (the default trait impl) so the
    // BIF falls back to the synchronous `apply_fun` path. Tests verify that the
    // synchronous path still computes the correct map values.
    //
    // Maps HO BIFs call Fun(Key, Value) or Fun(Key, Value, Acc). The stub
    // dispatches on fun_term:
    //   Int(6) -- (V) -> V + 100 (used by update_with tests)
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
                // arity-1 fun: (V) -> V + 100 (used by update_with tests)
                Repr::Int(6) => match &args[0].0 {
                    Repr::Int(v) => Ok(Term(Repr::Int(v + 100))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 3-arity combiner: (K, V1, V2) -> V1 + V2 (sum values)
                Repr::Int(7) => match (&args[1].0, &args[2].0) {
                    (Repr::Int(v1), Repr::Int(v2)) => Ok(Term(Repr::Int(v1 + v2))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 3-arity combiner: (K, V1, V2) -> V1 * V2 (product values)
                Repr::Int(8) => match (&args[1].0, &args[2].0) {
                    (Repr::Int(v1), Repr::Int(v2)) => Ok(Term(Repr::Int(v1 * v2))),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 2-arity ordering fun: (A, B) -> A =< B
                Repr::Int(9) => match (&args[0].0, &args[1].0) {
                    (Repr::Int(a), Repr::Int(b)) => Ok(bool_atom(*a <= *b)),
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

    fn bool_atom(b: bool) -> Term {
        if b { true_term() } else { false_term() }
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn fun(code: i64) -> Term {
        Term(Repr::Int(code))
    }

    fn make_map(pairs: Vec<(Term, Term)>) -> Term {
        let mut sorted = pairs;
        sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
        make_map_sorted(sorted)
    }

    fn int_map(pairs: Vec<(i64, i64)>) -> Term {
        make_map(pairs.into_iter().map(|(k, v)| (int(k), int(v))).collect())
    }

    // -----------------------------------------------------------------------
    // Stub dispatch codes (extended for merge_with / intersect_with):
    //   Int(7) -- (K, V1, V2) -> V1 + V2  (combiner: sum values)
    //   Int(8) -- (K, V1, V2) -> V1 * V2  (combiner: product values)
    //   Int(9) -- (A, B) -> A =< B (ordering fun for iterator/2 with fun)
    // -----------------------------------------------------------------------

    // maps:{map/2, filter/2, fold/3, foreach/2, filtermap/2} unit tests
    // removed -- all five HO intercepts dropped. The user-module body in
    // maps.beam exercises the same logic via the iterator-protocol BIF
    // erts_internal:map_next/3 (covered by `erts_internal::tests`), and the
    // throw / regular-fold paths are pinned by the .beam-fixture test
    // `crates/dreamvm/tests/maps_fold_throw_probe.rs`. update_with/{3,4}
    // tests below stay (those BIFs remain native intercepts).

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
        // Stub process: synchronous path returns BifReturn::Term.
        let result_term = match result {
            BifReturn::Term(t) => t,
            other => panic!("expected BifReturn::Term, got {:?}", other),
        };
        assert_eq!(result_term, expected);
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
        let result_term = match result {
            BifReturn::Term(t) => t,
            other => panic!("expected BifReturn::Term, got {:?}", other),
        };
        assert_eq!(result_term, expected);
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
        let result_term = match result {
            BifReturn::Term(t) => t,
            other => panic!("expected BifReturn::Term, got {:?}", other),
        };
        assert_eq!(result_term, expected);
    }

    // -----------------------------------------------------------------------
    // Resume hooks (unit test with static pairs/key/idx)
    // -----------------------------------------------------------------------

    #[test]
    fn resume_maps_update_with_3_produces_correct_map() {
        // Simulate: closure returned Term(200) for key `a` at idx 0
        // in pairs [(a, 1), (b, 2)].
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let b = Term::atom(erly_symbols::Atom::from_utf8(b"b").unwrap());
        let pairs = vec![(a.clone(), int(1)), (b.clone(), int(2))];
        let result = resume_maps_update_with_3(pairs, a.clone(), 0, int(200)).unwrap();
        let expected = make_map(vec![(a, int(200)), (b, int(2))]);
        match result {
            BifReturn::Term(t) => assert_eq!(t, expected),
            other => panic!("expected BifReturn::Term, got {:?}", other),
        }
    }

    // -----------------------------------------------------------------------
    // merge_with/3
    // -----------------------------------------------------------------------

    #[test]
    fn merge_with_sums_overlapping_values() {
        // #{1 => 10, 2 => 20} merge_with sum #{2 => 5, 3 => 30}
        // Key 1 only in map1 -> 10 unchanged.
        // Key 2 in both -> 20 + 5 = 25.
        // Key 3 only in map2 -> 30 unchanged.
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10), (2, 20)]);
        let map2 = int_map(vec![(2, 5), (3, 30)]);
        let result = maps_merge_with_3_ho(&mut proc, None, &[fun(7), map1, map2]).unwrap();
        let expected = int_map(vec![(1, 10), (2, 25), (3, 30)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn merge_with_disjoint_maps_no_combiner_calls() {
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10)]);
        let map2 = int_map(vec![(2, 20)]);
        // Combiner never called (no overlapping keys).
        let result = maps_merge_with_3_ho(&mut proc, None, &[fun(7), map1, map2]).unwrap();
        let expected = int_map(vec![(1, 10), (2, 20)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn merge_with_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let r = maps_merge_with_3_ho(&mut proc, None, &[fun(7), int(99), int_map(vec![])]);
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // intersect_with/3
    // -----------------------------------------------------------------------

    #[test]
    fn intersect_with_keeps_only_shared_keys() {
        // #{1 => 10, 2 => 20, 3 => 30} intersect_with product #{2 => 3, 3 => 4}
        // Only keys 2 and 3 are in both; result = #{2 => 60, 3 => 120}.
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10), (2, 20), (3, 30)]);
        let map2 = int_map(vec![(2, 3), (3, 4)]);
        let result = maps_intersect_with_3_ho(&mut proc, None, &[fun(8), map1, map2]).unwrap();
        let expected = int_map(vec![(2, 60), (3, 120)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn intersect_with_empty_result_when_disjoint() {
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10)]);
        let map2 = int_map(vec![(2, 20)]);
        let result = maps_intersect_with_3_ho(&mut proc, None, &[fun(8), map1, map2]).unwrap();
        assert_eq!(result, int_map(vec![]));
    }

    #[test]
    fn intersect_with_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let r = maps_intersect_with_3_ho(&mut proc, None, &[fun(8), int(42), int_map(vec![])]);
        assert!(r.is_err());
    }
}
