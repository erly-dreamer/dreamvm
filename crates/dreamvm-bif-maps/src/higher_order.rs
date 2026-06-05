//! Higher-order `maps:*` BIFs (v0.4 A4, migrated to trap+resume in #54 chunks 4-5).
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
//! - `update_with/3`: line 629  `update_with(Key, Fun, Map) when ...`
//! - `update_with/4`: line 659  `update_with(Key, Fun, Init, Map) when ...`
//!
//! ## Notes
//!
//! - `iterator/1`, `iterator/2`, and `next/1` are deferred: they require
//!   the internal BEAM iterator protocol (`erts_internal:map_next`) which
//!   has no layer-6 equivalent. The interp returns `undef` for those MFAs.

#![forbid(unsafe_code)]

use dreamvm_bif_traits::BifProcess;
use dreamvm_error::{ApplyFunContinuation, BifReturn, Exception};
use dreamvm_term::Term;

use crate::helpers::{as_map, badkey, badmap, make_map_sorted, map_put};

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
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    let (idx, old_value) = match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => (idx, pairs[idx].1.clone()),
        Err(_) => return Err(badkey(key.clone())),
    };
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
                    pairs: pairs.clone(),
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
    let new_pairs = map_put(pairs.clone(), key.clone(), new_value);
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
    let pairs = as_map(map).ok_or_else(|| badmap(map.clone()))?;
    match pairs.binary_search_by(|(k, _)| k.cmp(key)) {
        Ok(idx) => {
            let old_value = pairs[idx].1.clone();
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
                            pairs: pairs.clone(),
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
            let new_pairs = map_put(pairs.clone(), key.clone(), new_value);
            Ok(BifReturn::Term(make_map_sorted(new_pairs)))
        }
        Err(_) => {
            // Key absent: insert Init directly, no fun call.
            let new_pairs = map_put(pairs.clone(), key.clone(), init.clone());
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
                _ => Err(Exception::badarg_no_interner()),
            }
        }
    }

    fn int(n: i64) -> Term {
        Term(Repr::Int(n))
    }

    fn make_map(pairs: Vec<(Term, Term)>) -> Term {
        let mut sorted = pairs;
        sorted.sort_by(|(a, _), (b, _)| a.cmp(b));
        make_map_sorted(sorted)
    }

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
}
