//! Higher-order `maps:*` BIFs (v0.4 A4 trap+resume + v0.6 gap-fill).
//!
//! `maps:update_with/{3,4}` take a `Fun` term as an argument.  They use the
//! trap+resume substrate (#54): when the implementation is a real interpreter
//! (`BifProcess::setup_closure_entry` returns `Some`), the closure is set up
//! for asynchronous dispatch and the BIF returns `NativeOutcome::ApplyFunCall`.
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
//! - `update_with/{3,4}` use the trap+resume substrate via `NativeOutcome::
//!   ApplyFunCall` when the implementation is a real interpreter; sync
//!   `apply_fun` fallback on stub processes.
//! - `merge_with`, `intersect_with`, and fun-order `iterator/2` use the sync
//!   `apply_fun` path. Trap-conversion is deferred to the `NativeOutcome::Trap` sweep.
//! - `map/2`, `filter/2`, `fold/3`, `foreach/2`, `filtermap/2` intercepts are
//!   DROPPED (run via maps.beam's user-module body through `erts_internal:map_next`).
//! - `iterator/1`, `iterator/2` (non-fun), `next/1` are implemented as pure
//!   BIFs in `iteration.rs`.

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{ApplyFunContinuation, Exception, NativeOutcome};
use dreamvm_term::Term;
use erly_symbols::Atom;

use crate::helpers::{
    as_map, badarg, badkey, badmap, is_function_of_arity, make_map_sorted, map_put,
    map_put_persistent, map_repr, map_repr_get,
};

/// Reborrow `Option<&mut C>` for one more iteration of a HO BIF loop.
#[inline]
fn reborrow_ctx<'a, C: ?Sized>(ctx: &'a mut Option<&mut C>) -> Option<&'a mut C> {
    ctx.as_deref_mut()
}

fn ok_term() -> Term {
    Term::atom(Atom::from_utf8(b"ok").expect("ok atom"))
}

#[inline]
fn callback_requested_halt<P: BifProcess + ?Sized>(
    process: &P,
    ctx: &Option<&mut P::Ctx<'_>>,
) -> bool {
    process.apply_fun_requested_halt(ctx.as_deref())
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
/// The BIF returns `NativeOutcome::ApplyFunCall { cont }` so the scheduler can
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
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let key = &args[0];
    let fun_term = &args[1];
    let map = &args[2];
    // OTP guard: update_with(Key, Fun, Map) when is_function(Fun, 1), is_map(Map).
    // On guard failure, error_type(Map) picks the class: {badmap, Map} if Map is
    // not a map, else badarg. So check map first (badmap), then Fun arity
    // (badarg) -- BEFORE the key lookup, so a missing key with an invalid Fun
    // raises badarg, not badkey.
    let repr = map_repr(map).ok_or_else(|| badmap(map.clone()))?;
    if !is_function_of_arity(fun_term, 1) {
        return Err(badarg());
    }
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
            return Ok(NativeOutcome::ApplyFunCall {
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
    if callback_requested_halt(process, &ctx) {
        return Ok(NativeOutcome::Return(ok_term()));
    }
    let new_pairs = map_put(pairs_owned, key.clone(), new_value);
    Ok(NativeOutcome::Return(make_map_sorted(new_pairs)))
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
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 4);
    let key = &args[0];
    let fun_term = &args[1];
    let init = &args[2];
    let map = &args[3];
    // OTP guard: update_with(Key, Fun, Init, Map) when is_function(Fun, 1),
    // is_map(Map). The guard is checked even on the absent-key (insert-Init)
    // path, so a valid map + invalid Fun raises badarg before Init is inserted.
    // Class on guard failure: {badmap, Map} if not a map, else badarg.
    let repr = map_repr(map).ok_or_else(|| badmap(map.clone()))?;
    if !is_function_of_arity(fun_term, 1) {
        return Err(badarg());
    }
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
                    return Ok(NativeOutcome::ApplyFunCall {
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
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            let new_pairs = map_put(pairs_owned, key.clone(), new_value);
            Ok(NativeOutcome::Return(make_map_sorted(new_pairs)))
        }
        None => {
            // Key absent: insert Init directly, no fun call. This is a plain
            // single-key upsert with no closure in flight, so it takes the
            // persistent O(log n) path rather than materialising the whole map.
            Ok(NativeOutcome::Return(map_put_persistent(
                map,
                key.clone(),
                init.clone(),
            )))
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
/// Returns `NativeOutcome::Return(updated_map)` -- a single fun call, no next
/// iteration.
pub fn resume_maps_update_with_3(
    pairs: Vec<(Term, Term)>,
    key: Term,
    _idx: usize,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    let new_pairs = map_put(pairs, key, closure_result);
    Ok(NativeOutcome::Return(make_map_sorted(new_pairs)))
}

/// Resume hook for `maps:update_with/4`. Same shape as `/3`.
pub fn resume_maps_update_with_4(
    pairs: Vec<(Term, Term)>,
    key: Term,
    _idx: usize,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    let new_pairs = map_put(pairs, key, closure_result);
    Ok(NativeOutcome::Return(make_map_sorted(new_pairs)))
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
/// We seed the result with Map1's pairs, then iterate over Map2: for each key
/// also in Map1 we call `Combiner(K, V1, V2)` (V1 from Map1, V2 from Map2);
/// keys only in Map2 are inserted as-is. The combiner always sees the OTP
/// argument order regardless of map sizes. (OTP iterates the smaller map and
/// reverses the combiner to do the same; DREAM does not size-optimise -- see
/// the perf note in the scope doc.)
///
/// Raises `error:badarg` if `Combiner` is not a 3-arity fun (checked first,
/// before the maps -- matching OTP's `error_type_merge_intersect`).
/// Raises `error:{badmap, M}` if Map1 or Map2 is not a map.
pub fn maps_merge_with_3_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let combiner = &args[0];
    let map1 = &args[1];
    let map2 = &args[2];

    // OTP guard: merge_with(Combiner, Map1, Map2) when is_map(Map1),
    // is_map(Map2), is_function(Combiner, 3). On guard failure,
    // error_type_merge_intersect raises badarg if the Combiner is not a 3-fun
    // (regardless of map validity), else {badmap, _}. So validate the Combiner
    // FIRST: an invalid combiner with a bad map must raise badarg, not badmap.
    if !is_function_of_arity(combiner, 3) {
        return Err(badarg());
    }
    let pairs1 = as_map(map1).ok_or_else(|| badmap(map1.clone()))?;
    let pairs2 = as_map(map2).ok_or_else(|| badmap(map2.clone()))?;

    // Pre-build `result` seeded with all of map1 plus every map2-only key
    // (inserted with NO combiner call -- matching OTP). Collisions (keys in
    // both) are recorded as a pending work-list and combined one fun call at a
    // time, so a parking combiner yields the scheduler. The combiner sees
    // `Fun(K, V1, V2)` with V1 from map1, V2 from map2 (OTP arg order),
    // regardless of map sizes.
    let mut result = pairs1.into_owned();
    let mut collisions: Vec<(usize, Term, Term, Term)> = Vec::new();
    for (k2, v2) in pairs2.iter() {
        match result.binary_search_by(|(k, _)| k.cmp(k2)) {
            Ok(idx) => {
                let v1 = result[idx].1.clone();
                collisions.push((idx, k2.clone(), v1, v2.clone()));
            }
            Err(idx) => {
                result.insert(idx, (k2.clone(), v2.clone()));
                // Indices recorded earlier shift by one if they were >= idx.
                for c in collisions.iter_mut() {
                    if c.0 >= idx {
                        c.0 += 1;
                    }
                }
            }
        }
    }

    if collisions.is_empty() {
        return Ok(NativeOutcome::Return(make_map_sorted(result)));
    }

    let (_, k, v1, v2) = collisions[0].clone();
    process.charge_reductions(1);
    if process
        .setup_closure_entry(combiner, &[k, v1, v2], reborrow_ctx(&mut ctx))?
        .is_some()
    {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::MapsMergeWith {
                result,
                collisions,
                next_idx: 1,
                fun_term: combiner.clone(),
            },
        })
    } else {
        // Synchronous fallback (stub processes / external funs).
        for (idx, k, v1, v2) in collisions {
            process.charge_reductions(1);
            let combined = process.apply_fun(combiner, &[k, v1, v2], reborrow_ctx(&mut ctx))?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            result[idx].1 = combined;
        }
        Ok(NativeOutcome::Return(make_map_sorted(result)))
    }
}

/// Resume `maps:merge_with/3`. Splice the combiner result into `result` at the
/// recorded index, then combine the next collision or finish.
pub fn resume_maps_merge_with<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    mut result: Vec<(Term, Term)>,
    collisions: Vec<(usize, Term, Term, Term)>,
    next_idx: usize,
    fun_term: Term,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    // The in-flight call was for collisions[next_idx - 1].
    let prev = &collisions[next_idx - 1];
    result[prev.0].1 = closure_result;
    if next_idx >= collisions.len() {
        return Ok(NativeOutcome::Return(make_map_sorted(result)));
    }
    let (_, k, v1, v2) = collisions[next_idx].clone();
    process.charge_reductions(1);
    if process
        .setup_closure_entry(&fun_term, &[k, v1, v2], reborrow_ctx(&mut ctx))?
        .is_some()
    {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::MapsMergeWith {
                result,
                collisions,
                next_idx: next_idx + 1,
                fun_term,
            },
        })
    } else {
        for (idx, k, v1, v2) in collisions.into_iter().skip(next_idx) {
            process.charge_reductions(1);
            let combined = process.apply_fun(&fun_term, &[k, v1, v2], reborrow_ctx(&mut ctx))?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            result[idx].1 = combined;
        }
        Ok(NativeOutcome::Return(make_map_sorted(result)))
    }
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
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 3);
    let combiner = &args[0];
    let map1 = &args[1];
    let map2 = &args[2];

    // OTP guard: intersect_with(Combiner, Map1, Map2) when is_map(Map1),
    // is_map(Map2), is_function(Combiner, 3). Same error precedence as
    // merge_with: an invalid Combiner raises badarg regardless of map validity,
    // so validate the Combiner FIRST.
    if !is_function_of_arity(combiner, 3) {
        return Err(badarg());
    }
    let pairs1 = as_map(map1).ok_or_else(|| badmap(map1.clone()))?;
    let pairs2 = as_map(map2).ok_or_else(|| badmap(map2.clone()))?;

    // Collect the shared keys (with both values) in sorted key order -- pairs1
    // is sorted, so the work-list is too. The combiner is called once per
    // shared key, `Fun(K, V1, V2)`, one trap+resume step at a time.
    let mut shared: Vec<(Term, Term, Term)> = Vec::new();
    for (k1, v1) in pairs1.iter() {
        if let Ok(idx2) = pairs2.binary_search_by(|(k, _)| k.cmp(k1)) {
            shared.push((k1.clone(), v1.clone(), pairs2[idx2].1.clone()));
        }
    }

    if shared.is_empty() {
        return Ok(NativeOutcome::Return(make_map_sorted(Vec::new())));
    }

    let (k, v1, v2) = shared[0].clone();
    process.charge_reductions(1);
    if process
        .setup_closure_entry(combiner, &[k, v1, v2], reborrow_ctx(&mut ctx))?
        .is_some()
    {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::MapsIntersectWith {
                shared,
                next_idx: 1,
                result: Vec::new(),
                fun_term: combiner.clone(),
            },
        })
    } else {
        let mut result: Vec<(Term, Term)> = Vec::with_capacity(shared.len());
        for (k, v1, v2) in shared {
            process.charge_reductions(1);
            let combined =
                process.apply_fun(combiner, &[k.clone(), v1, v2], reborrow_ctx(&mut ctx))?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            result.push((k, combined));
        }
        Ok(NativeOutcome::Return(make_map_sorted(result)))
    }
}

/// Resume `maps:intersect_with/3`. Push the combiner result, then combine the
/// next shared key or finish.
pub fn resume_maps_intersect_with<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    shared: Vec<(Term, Term, Term)>,
    next_idx: usize,
    mut result: Vec<(Term, Term)>,
    fun_term: Term,
    closure_result: Term,
) -> Result<NativeOutcome, Exception> {
    // The in-flight call was for shared[next_idx - 1].
    result.push((shared[next_idx - 1].0.clone(), closure_result));
    if next_idx >= shared.len() {
        return Ok(NativeOutcome::Return(make_map_sorted(result)));
    }
    let (k, v1, v2) = shared[next_idx].clone();
    process.charge_reductions(1);
    if process
        .setup_closure_entry(&fun_term, &[k, v1, v2], reborrow_ctx(&mut ctx))?
        .is_some()
    {
        Ok(NativeOutcome::ApplyFunCall {
            cont: ApplyFunContinuation::MapsIntersectWith {
                shared,
                next_idx: next_idx + 1,
                result,
                fun_term,
            },
        })
    } else {
        for (k, v1, v2) in shared.into_iter().skip(next_idx) {
            process.charge_reductions(1);
            let combined =
                process.apply_fun(&fun_term, &[k.clone(), v1, v2], reborrow_ctx(&mut ctx))?;
            if callback_requested_halt(process, &ctx) {
                return Ok(NativeOutcome::Return(ok_term()));
            }
            result.push((k, combined));
        }
        Ok(NativeOutcome::Return(make_map_sorted(result)))
    }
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
/// Raises `error:badarg` if `Map` is not a map or `Fun` is not a 2-arity fun.
/// (Unlike `iterator/1`, the `iterator/2` clauses all guard on `is_map(M)`, so
/// a non-map falls through to the final `badarg` clause -- not `{badmap, M}`.)
pub fn maps_iterator_2_fun_ho<P: BifProcess + ?Sized>(
    process: &mut P,
    mut ctx: Option<&mut P::Ctx<'_>>,
    args: &[Term],
) -> Result<NativeOutcome, Exception> {
    debug_assert_eq!(args.len(), 2);
    let map = &args[0];
    let fun = &args[1];

    // OTP: iterator(M, CmpFun) when is_map(M), is_function(CmpFun, 2). A non-map
    // or a non-2-fun falls to the final `iterator(M, Order) -> badarg` clause.
    let pairs = as_map(map).ok_or_else(badarg)?;
    if !is_function_of_arity(fun, 2) {
        return Err(badarg());
    }

    // OTP body: Keys = lists:sort(CmpFun, maps:keys(M)), [Keys | M]. Reuse the
    // lists comparator merge-sort driver (trap+resume), wrapping the sorted
    // keys as `[Keys | Map]` via SortPost::MapsIterator on completion.
    let keys: Vec<Term> = pairs.iter().map(|(k, _)| k.clone()).collect();
    dreamvm_bif_lists::start_resumable_sort(
        process,
        &mut ctx,
        fun,
        keys,
        dreamvm_error::SortPost::MapsIterator { map: map.clone() },
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::ReprView;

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
            // The HO BIFs now guard on `is_function(Fun, N)`, so the real
            // dispatch path only ever calls `apply_fun` with a `Repr::Fun`.
            // The stub encodes the "which fun" code in `FunClosure::index`.
            let code = match fun_term.view() {
                ReprView::Fun(f) => f.index,
                _ => return Err(Exception::badarg_no_interner()),
            };
            match code {
                // arity-1 fun: (V) -> V + 100 (used by update_with tests)
                6 => match args[0].view() {
                    ReprView::Int(v) => Ok(Term::int(v + 100)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 3-arity combiner: (K, V1, V2) -> V1 + V2 (sum values)
                7 => match (args[1].view(), args[2].view()) {
                    (ReprView::Int(v1), ReprView::Int(v2)) => Ok(Term::int(v1 + v2)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 3-arity combiner: (K, V1, V2) -> V1 * V2 (product values)
                8 => match (args[1].view(), args[2].view()) {
                    (ReprView::Int(v1), ReprView::Int(v2)) => Ok(Term::int(v1 * v2)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                // 2-arity ordering fun: (A, B) -> A =< B
                9 => match (args[0].view(), args[1].view()) {
                    (ReprView::Int(a), ReprView::Int(b)) => Ok(bool_atom(a <= b)),
                    _ => Err(Exception::badarg_no_interner()),
                },
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    /// Build a real `Repr::Fun` of the given arity. The `code` is stashed in
    /// `FunClosure::index` so `StubProcess::apply_fun` can dispatch on it.
    fn fun_of_arity(code: u32, arity: u32) -> Term {
        use dreamvm_term::{AtomIndex, FunClosure, FunKind};
        let m = AtomIndex::pack(erly_symbols::Atom::from_utf8(b"stub").unwrap(), 0, 0);
        Term::fun(FunClosure {
            module: m.clone(),
            function: m,
            arity,
            fun_label: 0,
            env: vec![],
            index: code,
            old_uniq: 0,
            new_uniq: None,
            kind: FunKind::Local,
            creator: None,
        })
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
        Term::int(n)
    }

    /// A 3-arity combiner fun (for merge_with / intersect_with tests).
    fn fun(code: u32) -> Term {
        fun_of_arity(code, 3)
    }

    fn make_map(pairs: Vec<(Term, Term)>) -> Term {
        let mut sorted = pairs;
        sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
        make_map_sorted(sorted)
    }

    fn int_map(pairs: Vec<(i64, i64)>) -> Term {
        make_map(pairs.into_iter().map(|(k, v)| (int(k), int(v))).collect())
    }

    /// Unwrap a synchronous `NativeOutcome::Return` (the StubProcess sync-fallback
    /// path always produces `Term`, never `ApplyFunCall`).
    fn term_of(result: NativeOutcome) -> Term {
        match result {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return (sync fallback), got {other:?}"),
        }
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
        let result =
            maps_update_with_3_ho(&mut proc, None, &[a, fun_of_arity(6, 1), input]).unwrap();
        // Stub process: synchronous path returns NativeOutcome::Return.
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
        };
        assert_eq!(result_term, expected);
    }

    #[test]
    fn maps_update_with_3_raises_badkey_when_missing() {
        let mut proc = StubProcess;
        let missing = Term::atom(erly_symbols::Atom::from_utf8(b"missing").unwrap());
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let input = make_map(vec![(a, int(1))]);
        let result = maps_update_with_3_ho(&mut proc, None, &[missing, fun_of_arity(6, 1), input]);
        assert!(result.is_err(), "must raise badkey when key absent");
    }

    #[test]
    fn maps_update_with_3_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let key = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let result = maps_update_with_3_ho(&mut proc, None, &[key, fun_of_arity(6, 1), int(42)]);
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
        let result =
            maps_update_with_4_ho(&mut proc, None, &[a, fun_of_arity(6, 1), int(999), input])
                .unwrap();
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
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
        let result = maps_update_with_4_ho(
            &mut proc,
            None,
            &[missing, fun_of_arity(6, 1), int(42), input],
        )
        .unwrap();
        let result_term = match result {
            NativeOutcome::Return(t) => t,
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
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
            NativeOutcome::Return(t) => assert_eq!(t, expected),
            other => panic!("expected NativeOutcome::Return, got {:?}", other),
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
        let result = term_of(maps_merge_with_3_ho(&mut proc, None, &[fun(7), map1, map2]).unwrap());
        let expected = int_map(vec![(1, 10), (2, 25), (3, 30)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn merge_with_disjoint_maps_no_combiner_calls() {
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10)]);
        let map2 = int_map(vec![(2, 20)]);
        // Combiner never called (no overlapping keys).
        let result = term_of(maps_merge_with_3_ho(&mut proc, None, &[fun(7), map1, map2]).unwrap());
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
        let result =
            term_of(maps_intersect_with_3_ho(&mut proc, None, &[fun(8), map1, map2]).unwrap());
        let expected = int_map(vec![(2, 60), (3, 120)]);
        assert_eq!(result, expected);
    }

    #[test]
    fn intersect_with_empty_result_when_disjoint() {
        let mut proc = StubProcess;
        let map1 = int_map(vec![(1, 10)]);
        let map2 = int_map(vec![(2, 20)]);
        let result =
            term_of(maps_intersect_with_3_ho(&mut proc, None, &[fun(8), map1, map2]).unwrap());
        assert_eq!(result, int_map(vec![]));
    }

    #[test]
    fn intersect_with_raises_badmap_on_non_map() {
        let mut proc = StubProcess;
        let r = maps_intersect_with_3_ho(&mut proc, None, &[fun(8), int(42), int_map(vec![])]);
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // Early callback validation (OTP guards is_function(...) before any work).
    // A bad fun is rejected even when no fun call would otherwise happen.
    // -----------------------------------------------------------------------

    /// `maps:update_with(K, BadFun, #{})` raises badarg (valid map, invalid Fun)
    /// before the key lookup -- NOT badkey.
    #[test]
    fn update_with_3_invalid_fun_raises_badarg_not_badkey() {
        let mut proc = StubProcess;
        let k = Term::atom(erly_symbols::Atom::from_utf8(b"k").unwrap());
        let bad_fun = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let r = maps_update_with_3_ho(&mut proc, None, &[k, bad_fun, int_map(vec![])]);
        assert!(r.is_err(), "valid map + invalid Fun must raise badarg");
    }

    /// `update_with/3` with a fun of the WRONG arity (2 instead of 1) raises badarg.
    #[test]
    fn update_with_3_wrong_arity_fun_raises_badarg() {
        let mut proc = StubProcess;
        let k = Term::atom(erly_symbols::Atom::from_utf8(b"k").unwrap());
        let r = maps_update_with_3_ho(&mut proc, None, &[k, fun_of_arity(6, 2), int_map(vec![])]);
        assert!(
            r.is_err(),
            "Fun of arity 2 must fail the is_function(_,1) guard"
        );
    }

    /// `maps:update_with(NewKey, BadFun, Init, #{a=>1})` raises badarg on the
    /// absent-key path: OTP's guard checks is_function before inserting Init.
    #[test]
    fn update_with_4_invalid_fun_absent_key_raises_badarg() {
        let mut proc = StubProcess;
        let new = Term::atom(erly_symbols::Atom::from_utf8(b"new").unwrap());
        let a = Term::atom(erly_symbols::Atom::from_utf8(b"a").unwrap());
        let bad_fun = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let input = make_map(vec![(a, int(1))]);
        let r = maps_update_with_4_ho(&mut proc, None, &[new, bad_fun, int(42), input]);
        assert!(
            r.is_err(),
            "absent key + invalid Fun must raise badarg, not insert Init"
        );
    }

    /// `maps:merge_with(BadFun, BadMap, #{})` raises badarg: an invalid combiner
    /// takes precedence over the bad map (OTP error_type_merge_intersect).
    #[test]
    fn merge_with_invalid_combiner_raises_badarg_over_badmap() {
        let mut proc = StubProcess;
        let bad_fun = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let r = maps_merge_with_3_ho(&mut proc, None, &[bad_fun, int(99), int_map(vec![])]);
        assert!(r.is_err());
    }

    /// `maps:merge_with(BadFun, #{}, #{})` (disjoint/empty, no collision) still
    /// raises badarg: the guard rejects the combiner up front.
    #[test]
    fn merge_with_invalid_combiner_empty_maps_raises_badarg() {
        let mut proc = StubProcess;
        let bad_fun = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let r = maps_merge_with_3_ho(
            &mut proc,
            None,
            &[bad_fun, int_map(vec![]), int_map(vec![])],
        );
        assert!(
            r.is_err(),
            "invalid combiner rejected even with no collisions"
        );
    }

    /// `maps:intersect_with(BadFun, #{}, #{})` (disjoint/empty) raises badarg
    /// up front.
    #[test]
    fn intersect_with_invalid_combiner_empty_maps_raises_badarg() {
        let mut proc = StubProcess;
        let bad_fun = Term::atom(erly_symbols::Atom::from_utf8(b"foo").unwrap());
        let r = maps_intersect_with_3_ho(
            &mut proc,
            None,
            &[bad_fun, int_map(vec![]), int_map(vec![])],
        );
        assert!(r.is_err());
    }

    // -----------------------------------------------------------------------
    // iterator/2 fun-order (maps_iterator_2_fun_ho)
    // -----------------------------------------------------------------------

    /// Fun-order iterator returns `[SortedKeys | Map]`, keys sorted by the fun.
    #[test]
    fn iterator_2_fun_sorts_keys_and_returns_key_list_path() {
        let mut proc = StubProcess;
        let m = int_map(vec![(2, 20), (1, 10), (3, 30)]);
        // fun(9): (A, B) -> A =< B -- ascending order.
        let r = term_of(
            maps_iterator_2_fun_ho(&mut proc, None, &[m.clone(), fun_of_arity(9, 2)]).unwrap(),
        );
        let ReprView::Cons(cell_h, cell_t) = r.view() else {
            panic!("expected [Keys | Map] Cons");
        };
        let keys = crate::helpers::list_to_vec(cell_h).expect("path is a proper key list");
        assert_eq!(keys, vec![int(1), int(2), int(3)]);
        assert_eq!(*cell_t, m, "tail must be the map");
    }

    /// Fun-order iterator on a non-map raises badarg (NOT badmap): iterator/2
    /// clauses guard on is_map(M).
    #[test]
    fn iterator_2_fun_non_map_raises_badarg() {
        let mut proc = StubProcess;
        let r = maps_iterator_2_fun_ho(&mut proc, None, &[int(42), fun_of_arity(9, 2)]);
        assert!(r.is_err());
    }

    /// Fun-order iterator with a wrong-arity comparator raises badarg.
    #[test]
    fn iterator_2_fun_wrong_arity_raises_badarg() {
        let mut proc = StubProcess;
        let m = int_map(vec![(1, 10)]);
        // arity-3 fun fails the is_function(_, 2) guard.
        let r = maps_iterator_2_fun_ho(&mut proc, None, &[m, fun_of_arity(9, 3)]);
        assert!(r.is_err());
    }
}
