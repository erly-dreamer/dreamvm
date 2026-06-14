//! Higher-order BIF differential oracle test (ADR 0008).
//!
//! Exercises 98 entries against pinned OTP 29.0.1 across the full fun-driven
//! `lists` and `maps` surface. The first 40 entries (the `build_vm` /
//! `ho_bif_oracle` fixture) established baseline coverage of `lists:map/2`,
//! `foldl/3`, `foldr/3`, `filter/2`, `foreach/2`, `filtermap/2`, `all/2`,
//! `any/2`, `sort/2`, `usort/2`, `merge/3`, `umerge/3`, `zipwith/{3,4}`,
//! `maps:map/2`, `filter/2`, `fold/3`, `merge_with/3`, `intersect_with/3`,
//! `iterator/2`.
//!
//! The 58 EXPANSION entries (the `build_vm_ext` / `ho_bif_oracle_ext` fixture,
//! at the bottom of this file) close the comprehensive-coverage gap the backlog
//! flagged. They add `lists:flatmap/2`, `mapfoldl/3`, `mapfoldr/3`,
//! `partition/2`, `search/2`, `takewhile/2`, `dropwhile/2`, `splitwith/2`, and
//! `maps:foreach/2`, `filtermap/2`, `update_with/{3,4}` -- and, for every HO
//! BIF, the behaviours where DREAM's native intercepts (lists: sort/usort/
//! merge/umerge/filtermap/zipwith; maps: update_with/merge_with/intersect_with/
//! iterator) most easily diverge from C BEAM:
//!
//!   * a fun that RAISES (error/throw/exit) -- the exact OTP class + reason must
//!     propagate; one entry also pins the user fun as the topmost stack frame.
//!   * a fun that returns the WRONG SHAPE -- OTP-transformed reasons
//!     ({bad_filter, V}, {case_clause, V}, function_clause, {badkey, K}).
//!   * the EMPTY collection (the n=0 short-circuit).
//!   * a LARGE collection (>= 5000 elements) -- forces preemption / yield
//!     mid-fold, exercising the trap/resume continuation path.
//!   * ORDERING (foldl vs foldr accumulation order, sort/usort stability,
//!     mapfoldl vs mapfoldr, takewhile/dropwhile/splitwith boundaries).
//!
//! # Why this lives in `dreamvm`, not `dreamvm-bif-lists`
//!
//! HO BIFs dispatch through `HoBifTable::dispatch::<P>`, not `BifTable`.
//! Calling them requires a `P: BifProcess` that implements `apply_fun`,
//! which resolves a `FunClosure` backed by loaded bytecode from the
//! interpreter. Adding that dependency to `dreamvm-bif-lists` would create a
//! layer-7 -> layer-6 cycle (dreamvm-interp depends on dreamvm-bif-lists).
//!
//! The top-level `dreamvm` crate owns the full stack, making it the correct
//! home for any test that needs both a BIF table and a live interpreter.
//!
//! # Oracle approach
//!
//! Each entry is a function in `ho_bif_oracle.erl` compiled against OTP
//! 29.0.1. The function calls the HO BIF with a concrete fun and returns
//! the result. DREAM runs it via `Vm::run_scheduled`; the output is
//! compared against the OTP-canonical expected value documented in
//! `sources/ho_bif_oracle.erl` and verified there against OTP 29.0.1.
//!
//! ADR 0008: real `.beam` fixtures; no mocks.

use dreamvm::Vm;
use dreamvm_term::ReprView;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Boot a fresh VM with the HO BIF oracle fixture and its dependencies loaded.
///
/// Preloads (in dependency order):
///   otp/lists -- stdlib lists module; provides lists:map/2, foldl/3, etc.
///   otp/maps  -- stdlib maps module; provides maps:map/2, fold/3, etc.
///   ho_bif_oracle -- the oracle fixture module itself.
fn build_vm() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("otp/lists fixture present"),
    )
    .expect("otp/lists must load");
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("maps").expect("otp/maps fixture present"),
    )
    .expect("otp/maps must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ho_bif_oracle"))
        .expect("ho_bif_oracle.beam must load");
    vm
}

/// Run `ho_bif_oracle:F/0` and return the result term.
fn run(vm: &mut Vm, fun: &str) -> dreamvm_term::Term {
    vm.run_scheduled("ho_bif_oracle", fun, &[])
        .unwrap_or_else(|e| panic!("ho_bif_oracle:{fun}/0 failed: {e:?}"))
}

/// Convert a DREAM proper list of integers to a `Vec<i64>`.
fn list_to_vec(t: &dreamvm_term::Term) -> Vec<i64> {
    let mut v = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(pair_h, pair_t) => {
                let (head, tail) = (pair_h, pair_t);
                match head.view() {
                    ReprView::Int(n) => v.push(n),
                    _ => panic!("expected Int list element, got {head:?}"),
                }
                cur = tail;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
    v
}

/// Extract an integer from a DREAM term.
fn as_int(t: &dreamvm_term::Term) -> i64 {
    match t.view() {
        ReprView::Int(n) => n,
        _ => panic!("expected integer term, got {t:?}"),
    }
}

/// Extract an atom name from a DREAM term.
fn as_atom(t: &dreamvm_term::Term) -> String {
    match t.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        _ => panic!("expected atom term, got {t:?}"),
    }
}

// ---------------------------------------------------------------------------
// lists:map/2 entries
// ---------------------------------------------------------------------------

/// lists:map(fun(X) -> X*2 end, [1,2,3,4]) = [2,4,6,8]
/// OTP 29.0.1 verified.
#[test]
fn lists_map_double() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_map_double");
    assert_eq!(
        list_to_vec(&result),
        vec![2, 4, 6, 8],
        "lists:map/2 must double each element"
    );
}

/// lists:map(fun(X) -> X end, []) = []
#[test]
fn lists_map_empty() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_map_empty");
    assert_eq!(
        list_to_vec(&result),
        Vec::<i64>::new(),
        "lists:map/2 on empty list must return []"
    );
}

/// lists:map(fun(X) -> -X end, [1,2,3]) = [-1,-2,-3]
/// OTP 29.0.1 verified.
#[test]
fn lists_map_negate() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_map_negate");
    assert_eq!(
        list_to_vec(&result),
        vec![-1, -2, -3],
        "lists:map/2 must negate each element"
    );
}

// ---------------------------------------------------------------------------
// lists:foldl/3 entries
// ---------------------------------------------------------------------------

/// lists:foldl(fun(X, A) -> X+A end, 0, [1,2,3,4]) = 10
/// OTP 29.0.1 verified.
#[test]
fn lists_foldl_sum() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_foldl_sum");
    assert_eq!(
        as_int(&result),
        10,
        "lists:foldl/3 must sum [1,2,3,4] to 10"
    );
}

/// lists:foldl(fun(X, A) -> X+A end, 42, []) = 42
#[test]
fn lists_foldl_empty() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_foldl_empty");
    assert_eq!(
        as_int(&result),
        42,
        "lists:foldl/3 on empty list must return initial accumulator"
    );
}

/// lists:foldl(fun(X, A) -> X*A end, 1, [1,2,3,4,5]) = 120
/// OTP 29.0.1 verified.
#[test]
fn lists_foldl_product() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_foldl_product");
    assert_eq!(as_int(&result), 120, "lists:foldl/3 must compute 5! = 120");
}

// ---------------------------------------------------------------------------
// lists:foldr/3 entry
// ---------------------------------------------------------------------------

/// lists:foldr(fun(X, A) -> X+A end, 0, [1,2,3,4]) = 10
/// OTP 29.0.1 verified.
#[test]
fn lists_foldr_sum() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_foldr_sum");
    assert_eq!(
        as_int(&result),
        10,
        "lists:foldr/3 must sum [1,2,3,4] to 10"
    );
}

// ---------------------------------------------------------------------------
// lists:filter/2 entries
// ---------------------------------------------------------------------------

/// lists:filter(fun(X) -> X rem 2 == 0 end, [1,2,3,4,5]) = [2,4]
/// OTP 29.0.1 verified.
#[test]
fn lists_filter_evens() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_filter_evens");
    assert_eq!(
        list_to_vec(&result),
        vec![2, 4],
        "lists:filter/2 must keep only even elements"
    );
}

/// lists:filter(fun(X) -> X > 10 end, [1,2,3]) = []
#[test]
fn lists_filter_none() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_filter_none");
    assert_eq!(
        list_to_vec(&result),
        Vec::<i64>::new(),
        "lists:filter/2 must return [] when no element passes"
    );
}

/// lists:filter(fun(X) -> X > 0 end, [1,2,3]) = [1,2,3]
#[test]
fn lists_filter_all() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_filter_all");
    assert_eq!(
        list_to_vec(&result),
        vec![1, 2, 3],
        "lists:filter/2 must return original list when all pass"
    );
}

// ---------------------------------------------------------------------------
// lists:foreach/2 entry
// ---------------------------------------------------------------------------

/// lists:foreach(fun(X) -> X end, [1,2,3]) = ok
/// OTP 29.0.1 verified.
#[test]
fn lists_foreach_returns_ok() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_foreach_returns_ok");
    assert_eq!(
        as_atom(&result),
        "ok",
        "lists:foreach/2 must always return ok"
    );
}

// ---------------------------------------------------------------------------
// lists:filtermap/2 entry
// ---------------------------------------------------------------------------

/// lists:filtermap(fun(X) when X rem 2==0 -> {true, X*10}; (_) -> false end, [1,2,3,4,5])
/// = [20, 40]
/// OTP 29.0.1 verified.
#[test]
fn lists_filtermap_doubles() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_filtermap_doubles");
    assert_eq!(
        list_to_vec(&result),
        vec![20, 40],
        "lists:filtermap/2 must keep even elements multiplied by 10"
    );
}

// ---------------------------------------------------------------------------
// lists:all/2 entries
// ---------------------------------------------------------------------------

/// lists:all(fun(X) -> X > 0 end, [1,2,3]) = true
/// OTP 29.0.1 verified.
#[test]
fn lists_all_true() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_all_true");
    assert_eq!(
        as_atom(&result),
        "true",
        "lists:all/2 must return true when all elements satisfy predicate"
    );
}

/// lists:all(fun(X) -> X > 5 end, [1,2,3]) = false
#[test]
fn lists_all_false_short_circuit() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_all_false_short_circuit");
    assert_eq!(
        as_atom(&result),
        "false",
        "lists:all/2 must return false and short-circuit on first failing element"
    );
}

// ---------------------------------------------------------------------------
// lists:any/2 entries
// ---------------------------------------------------------------------------

/// lists:any(fun(X) -> X > 2 end, [1,2,3]) = true
/// OTP 29.0.1 verified.
#[test]
fn lists_any_true() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_any_true");
    assert_eq!(
        as_atom(&result),
        "true",
        "lists:any/2 must return true when any element satisfies predicate"
    );
}

/// lists:any(fun(X) -> X > 10 end, [1,2,3]) = false
#[test]
fn lists_any_false() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_any_false");
    assert_eq!(
        as_atom(&result),
        "false",
        "lists:any/2 must return false when no element satisfies predicate"
    );
}

// ---------------------------------------------------------------------------
// maps:map/2 entries
// ---------------------------------------------------------------------------

/// maps:map(fun(_K, V) -> V*2 end, #{1 => 10, 2 => 20}) = #{1 => 20, 2 => 40}
/// Fixture returns {maps:get(1,M), maps:get(2,M)} = {20, 40}.
/// OTP 29.0.1 verified.
#[test]
fn maps_map_double_values() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_map_double_values");
    let ReprView::Tuple(elems) = result.view() else {
        panic!("expected 2-tuple {{20, 40}}, got {result:?}");
    };
    assert_eq!(elems.len(), 2, "expected 2-tuple, got {result:?}");
    assert_eq!(
        as_int(&elems[0]),
        20,
        "maps:map/2 double: get(1) must be 20"
    );
    assert_eq!(
        as_int(&elems[1]),
        40,
        "maps:map/2 double: get(2) must be 40"
    );
}

/// map_size(maps:map(fun(_K, V) -> V end, #{})) = 0
#[test]
fn maps_map_empty() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_map_empty");
    assert_eq!(
        as_int(&result),
        0,
        "maps:map/2 on empty map must return empty map (size 0)"
    );
}

// ---------------------------------------------------------------------------
// maps:filter/2 entries
// ---------------------------------------------------------------------------

/// map_size(maps:filter(fun(_K, V) -> V > 15 end, #{1=>10, 2=>20, 3=>30})) = 2
/// OTP 29.0.1 verified.
#[test]
fn maps_filter_keeps_large() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_filter_keeps_large");
    assert_eq!(
        as_int(&result),
        2,
        "maps:filter/2 must keep only entries with value > 15 (size 2)"
    );
}

/// map_size(maps:filter(fun(_K, V) -> V > 100 end, #{1=>10, 2=>20})) = 0
#[test]
fn maps_filter_empty_result() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_filter_empty_result");
    assert_eq!(
        as_int(&result),
        0,
        "maps:filter/2 must return empty map when nothing passes (size 0)"
    );
}

// ---------------------------------------------------------------------------
// maps:fold/3 entries
// ---------------------------------------------------------------------------

/// maps:fold(fun(_K, V, Acc) -> Acc + V end, 0, #{1=>10, 2=>20, 3=>30}) = 60
/// OTP 29.0.1 verified.
#[test]
fn maps_fold_sum_values() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_fold_sum_values");
    assert_eq!(as_int(&result), 60, "maps:fold/3 must sum all values to 60");
}

/// maps:fold(fun(_K, V, Acc) -> Acc + V end, 42, #{}) = 42
#[test]
fn maps_fold_empty() {
    let mut vm = build_vm();
    let result = run(&mut vm, "maps_fold_empty");
    assert_eq!(
        as_int(&result),
        42,
        "maps:fold/3 on empty map must return initial accumulator"
    );
}

// ---------------------------------------------------------------------------
// #54 yieldable native HO BIFs (trap+resume). RESULTS must be byte-identical
// to OTP 29.0.1 (verified in the fixture comments) -- the migration only
// changes WHEN control returns to the scheduler, never WHAT value is produced.
// These entries pass before and after the trap+resume conversion (the sync
// fallback and the trap path compute the same values), which is the
// differential regression guarantee (ADR 0008).
// ---------------------------------------------------------------------------

/// Helper: extract a fixed-arity tuple's elements.
fn as_tuple(t: &dreamvm_term::Term) -> Vec<dreamvm_term::Term> {
    match t.view() {
        ReprView::Tuple(elems) => elems.to_vec(),
        _ => panic!("expected tuple, got {t:?}"),
    }
}

#[test]
fn lists_sort2_ascending() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_sort2_ascending")),
        vec![1, 2, 3, 4, 5]
    );
}

#[test]
fn lists_sort2_reverse() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_sort2_reverse")),
        vec![5, 4, 3, 2, 1]
    );
}

/// Stability: ties keep input order. The fixture sorts {Key, Tag} pairs by Key;
/// the tags must preserve input order among equal keys.
#[test]
fn lists_sort2_stable_ties() {
    let mut vm = build_vm();
    let result = run(&mut vm, "lists_sort2_stable_ties");
    // Expected [{1,b},{1,d},{2,a},{2,c}] -- read the (key, tag) pairs.
    let pairs: Vec<(i64, String)> = list_to_vec_pairs(&result);
    assert_eq!(
        pairs,
        vec![
            (1, "b".into()),
            (1, "d".into()),
            (2, "a".into()),
            (2, "c".into())
        ],
        "merge-sort must be stable: equal keys keep input order"
    );
}

/// Read a proper list of `{Int, Atom}` tuples.
fn list_to_vec_pairs(t: &dreamvm_term::Term) -> Vec<(i64, String)> {
    let mut v = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                let elems = as_tuple(h);
                v.push((as_int(&elems[0]), as_atom(&elems[1])));
                cur = tl;
            }
            other => panic!("expected proper list, got {other:?}"),
        }
    }
    v
}

#[test]
fn lists_sort2_empty() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_sort2_empty")),
        Vec::<i64>::new()
    );
}

#[test]
fn lists_usort2_dedup() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_usort2_dedup")),
        vec![1, 2, 3]
    );
}

#[test]
fn lists_usort2_singleton() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_usort2_singleton")),
        vec![7]
    );
}

#[test]
fn lists_merge3_disjoint() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_merge3_disjoint")),
        vec![1, 2, 3, 4, 5, 6]
    );
}

#[test]
fn lists_merge3_stable_ties() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_merge3_stable_ties")),
        vec![3, 4, 5, 5],
        "merge stability: equal elements take from L1 first"
    );
}

#[test]
fn lists_umerge3_dedup() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_umerge3_dedup")),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn lists_filtermap2_mixed() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_filtermap2_mixed")),
        vec![20, 40],
        "filtermap {{true,V}} and false arms"
    );
}

#[test]
fn lists_filtermap2_keep_true() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_filtermap2_keep_true")),
        vec![1, 2, 3],
        "filtermap bare-true keep-unchanged arm"
    );
}

#[test]
fn lists_zipwith3_pairs() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_zipwith3_pairs")),
        vec![11, 22, 33]
    );
}

#[test]
fn lists_zipwith34_triples() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "lists_zipwith34_triples")),
        vec![111, 222]
    );
}

#[test]
fn maps_merge_with3_collide() {
    let mut vm = build_vm();
    let elems = as_tuple(&run(&mut vm, "maps_merge_with3_collide"));
    // {V1, V2, V3} for keys 1,2,3 -- key 2 collides: 20+5=25.
    assert_eq!(
        (as_int(&elems[0]), as_int(&elems[1]), as_int(&elems[2])),
        (10, 25, 30)
    );
}

#[test]
fn maps_merge_with3_disjoint() {
    let mut vm = build_vm();
    assert_eq!(
        as_int(&run(&mut vm, "maps_merge_with3_disjoint")),
        2,
        "disjoint merge_with: no combiner call, size 2"
    );
}

#[test]
fn maps_intersect_with3_shared() {
    let mut vm = build_vm();
    let elems = as_tuple(&run(&mut vm, "maps_intersect_with3_shared"));
    // {V2, V3, size} -- products of shared keys 2,3.
    assert_eq!(
        (as_int(&elems[0]), as_int(&elems[1]), as_int(&elems[2])),
        (60, 120, 2)
    );
}

#[test]
fn maps_intersect_with3_empty() {
    let mut vm = build_vm();
    assert_eq!(as_int(&run(&mut vm, "maps_intersect_with3_empty")), 0);
}

#[test]
fn maps_iterator2_fun_keys() {
    let mut vm = build_vm();
    assert_eq!(
        list_to_vec(&run(&mut vm, "maps_iterator2_fun_keys")),
        vec![1, 2, 3],
        "maps:iterator/2 fun-order returns [SortedKeys | Map]"
    );
}

// ===========================================================================
// EXPANSION: comprehensive lists + maps HO BIF differential coverage.
//
// Driven by the `ho_bif_oracle_ext` fixture. Each entry below compares DREAM's
// output against the OTP 29.0.1 value documented in the fixture (verified via
// `erlc +deterministic` + `erl -s <mod> <fn>`). Error cases assert on the
// CLASS + REASON pair (the behaviourally-significant part), which is exactly
// where a native HO BIF can silently swallow or mis-shape an exception.
// ===========================================================================

/// Boot a fresh VM with the EXPANSION fixture + otp/lists + otp/maps.
fn build_vm_ext() -> Vm {
    let mut vm = Vm::new();
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("lists").expect("otp/lists fixture present"),
    )
    .expect("otp/lists must load");
    vm.load_bytes(
        dreamvm_test_fixtures::otp_fixture_bytes("maps").expect("otp/maps fixture present"),
    )
    .expect("otp/maps must load");
    vm.load_bytes(dreamvm_test_fixtures::fixture_bytes("ho_bif_oracle_ext"))
        .expect("ho_bif_oracle_ext.beam must load");
    vm
}

/// Run `ho_bif_oracle_ext:F/0` and return the result term.
fn run_ext(vm: &mut Vm, fun: &str) -> dreamvm_term::Term {
    vm.run_scheduled("ho_bif_oracle_ext", fun, &[])
        .unwrap_or_else(|e| panic!("ho_bif_oracle_ext:{fun}/0 failed: {e:?}"))
}

/// Decode a `{caught, Class, Reason}` tuple into `(class_atom, reason_term)`.
///
/// Error oracle entries wrap the HO BIF call in a try/catch and return this
/// tagged tuple so the differential compares the OTP exception class + reason
/// without depending on OTP-internal stacktrace line numbers.
fn as_caught(t: &dreamvm_term::Term) -> (String, dreamvm_term::Term) {
    let elems = as_tuple(t);
    assert!(
        elems.len() == 3 || elems.len() == 4,
        "expected {{caught, Class, Reason[, TopFun]}}, got {t:?}"
    );
    assert_eq!(
        as_atom(&elems[0]),
        "caught",
        "expected `caught` tag (the HO BIF should have RAISED), got {t:?}"
    );
    (as_atom(&elems[1]), elems[2].clone())
}

/// Assert a `{caught, Class, Reason}` where Reason is a bare atom.
fn assert_caught_atom(t: &dreamvm_term::Term, class: &str, reason: &str) {
    let (c, r) = as_caught(t);
    assert_eq!(c, class, "exception class mismatch in {t:?}");
    assert_eq!(as_atom(&r), reason, "exception reason mismatch in {t:?}");
}

/// Assert a `{caught, error, {Tag, Inner}}` reason 2-tuple (e.g. bad_filter,
/// case_clause, badkey). `inner` is matched against the second element's atom.
fn assert_caught_tagged(t: &dreamvm_term::Term, tag: &str, inner: &str) {
    let (c, r) = as_caught(t);
    assert_eq!(c, "error", "exception class must be error in {t:?}");
    let re = as_tuple(&r);
    assert_eq!(
        re.len(),
        2,
        "expected 2-tuple reason {{Tag, Inner}}, got {r:?}"
    );
    assert_eq!(as_atom(&re[0]), tag, "reason tag mismatch in {r:?}");
    assert_eq!(as_atom(&re[1]), inner, "reason inner mismatch in {r:?}");
}

// --- lists OTP-body BIFs: results + ordering ---

#[test]
fn ext_lists_foldl_order() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_foldl_order")),
        vec![3, 2, 1],
        "foldl accumulates left-to-right: [3,2,1]"
    );
}

#[test]
fn ext_lists_foldr_order() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_foldr_order")),
        vec![1, 2, 3],
        "foldr accumulates right-to-left: [1,2,3]"
    );
}

#[test]
fn ext_lists_flatmap_doubles() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_flatmap_doubles")),
        vec![1, 1, 2, 2, 3, 3]
    );
}

#[test]
fn ext_lists_mapfoldl_pair() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_mapfoldl_pair"));
    assert_eq!(list_to_vec(&elems[0]), vec![2, 4, 6], "mapped list");
    assert_eq!(as_int(&elems[1]), 6, "final accumulator");
}

#[test]
fn ext_lists_mapfoldr_pair() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_mapfoldr_pair"));
    assert_eq!(list_to_vec(&elems[0]), vec![2, 4, 6], "mapped list");
    assert_eq!(as_int(&elems[1]), 6, "final accumulator");
}

#[test]
fn ext_lists_partition_split() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_partition_split"));
    assert_eq!(list_to_vec(&elems[0]), vec![2, 4], "satisfying");
    assert_eq!(list_to_vec(&elems[1]), vec![1, 3, 5], "not satisfying");
}

#[test]
fn ext_lists_search_found() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_search_found"));
    assert_eq!(as_atom(&elems[0]), "value");
    assert_eq!(as_int(&elems[1]), 3, "first element > 2");
}

#[test]
fn ext_lists_search_none() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_atom(&run_ext(&mut vm, "lists_search_none")),
        "false",
        "search returns the atom false when nothing matches"
    );
}

#[test]
fn ext_lists_takewhile_prefix() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_takewhile_prefix")),
        vec![1, 2],
        "takewhile stops at the first false"
    );
}

#[test]
fn ext_lists_dropwhile_suffix() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_dropwhile_suffix")),
        vec![3, 4, 1]
    );
}

#[test]
fn ext_lists_splitwith_boundary() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_splitwith_boundary"));
    assert_eq!(list_to_vec(&elems[0]), vec![1, 2], "prefix");
    assert_eq!(list_to_vec(&elems[1]), vec![3, 1], "suffix");
}

// --- lists OTP-body BIFs: large (preemption / yield) ---

#[test]
fn ext_lists_foldl_large() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_int(&run_ext(&mut vm, "lists_foldl_large")),
        50_005_000,
        "sum of 1..10000 across a yield-spanning fold"
    );
}

#[test]
fn ext_lists_map_large_sum() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "lists_map_large_sum")), 25_005_000);
}

// --- lists OTP-body BIFs: empty ---

#[test]
fn ext_lists_flatmap_empty() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_flatmap_empty")),
        Vec::<i64>::new()
    );
}

#[test]
fn ext_lists_partition_empty() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "lists_partition_empty"));
    assert_eq!(list_to_vec(&elems[0]), Vec::<i64>::new());
    assert_eq!(list_to_vec(&elems[1]), Vec::<i64>::new());
}

// --- lists native intercepts: stress ---

#[test]
fn ext_lists_sort_large_head() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_int(&run_ext(&mut vm, "lists_sort_large_head")),
        1,
        "sort of reversed 1..5000 across yields; head is 1"
    );
}

#[test]
fn ext_lists_usort_stable_keep_first() {
    let mut vm = build_vm_ext();
    let result = run_ext(&mut vm, "lists_usort_stable_keep_first");
    let pairs = list_to_vec_pairs(&result);
    assert_eq!(
        pairs,
        vec![(1, "a".into()), (2, "c".into())],
        "usort keeps the FIRST of equal-key elements"
    );
}

#[test]
fn ext_lists_filtermap_large_len() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "lists_filtermap_large_len")), 5000);
}

#[test]
fn ext_lists_zipwith_empty() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "lists_zipwith_empty")),
        Vec::<i64>::new()
    );
}

// --- lists: fun RAISES (exact class + reason) ---

#[test]
fn ext_lists_map_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_map_raise"), "error", "boom");
}

/// The topmost stacktrace frame must be the USER FUN, not the BIF (BEAM-faithful).
#[test]
fn ext_lists_map_raise_top_frame() {
    let mut vm = build_vm_ext();
    let result = run_ext(&mut vm, "lists_map_raise_top_frame");
    let elems = as_tuple(&result);
    assert_eq!(elems.len(), 4, "expected {{caught, Class, Reason, TopFun}}");
    assert_eq!(as_atom(&elems[0]), "caught");
    assert_eq!(as_atom(&elems[1]), "error");
    assert_eq!(as_atom(&elems[2]), "boom");
    let top = as_atom(&elems[3]);
    assert!(
        top.contains("lists_map_raise_top_frame") && top.contains("fun"),
        "top stacktrace frame must be the user fun, got {top:?}"
    );
}

#[test]
fn ext_lists_foldl_throw() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_foldl_throw"), "throw", "stop");
}

#[test]
fn ext_lists_foreach_exit() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_foreach_exit"), "exit", "bye");
}

#[test]
fn ext_lists_foldr_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_foldr_raise"), "error", "boom");
}

#[test]
fn ext_lists_flatmap_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_flatmap_raise"), "error", "boom");
}

#[test]
fn ext_lists_mapfoldl_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_mapfoldl_raise"), "error", "boom");
}

#[test]
fn ext_lists_partition_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_partition_raise"), "error", "boom");
}

#[test]
fn ext_lists_search_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_search_raise"), "error", "boom");
}

#[test]
fn ext_lists_takewhile_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_takewhile_raise"), "error", "boom");
}

#[test]
fn ext_lists_dropwhile_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_dropwhile_raise"), "error", "boom");
}

#[test]
fn ext_lists_splitwith_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_splitwith_raise"), "error", "boom");
}

#[test]
fn ext_lists_sort_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_sort_raise"), "error", "boom");
}

#[test]
fn ext_lists_zipwith_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "lists_zipwith_raise"), "error", "boom");
}

// --- lists: fun returns WRONG SHAPE (OTP-transformed reasons) ---

#[test]
fn ext_lists_filter_bad_filter() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(
        &run_ext(&mut vm, "lists_filter_bad_filter"),
        "bad_filter",
        "not_a_bool",
    );
}

#[test]
fn ext_lists_all_case_clause() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(
        &run_ext(&mut vm, "lists_all_case_clause"),
        "case_clause",
        "maybe_val",
    );
}

#[test]
fn ext_lists_any_case_clause() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(
        &run_ext(&mut vm, "lists_any_case_clause"),
        "case_clause",
        "maybe_val",
    );
}

/// filtermap with a bad return shape {true} (arity 1) -> {case_clause, {true}}.
#[test]
fn ext_lists_filtermap_case_clause() {
    let mut vm = build_vm_ext();
    let (c, r) = as_caught(&run_ext(&mut vm, "lists_filtermap_case_clause"));
    assert_eq!(c, "error");
    let re = as_tuple(&r);
    assert_eq!(as_atom(&re[0]), "case_clause");
    let inner = as_tuple(&re[1]);
    assert_eq!(inner.len(), 1, "inner bad return is the 1-tuple {{true}}");
    assert_eq!(as_atom(&inner[0]), "true");
}

#[test]
fn ext_lists_zipwith_function_clause() {
    let mut vm = build_vm_ext();
    assert_caught_atom(
        &run_ext(&mut vm, "lists_zipwith_function_clause"),
        "error",
        "function_clause",
    );
}

// --- maps OTP-body BIFs: results + large + empty ---

#[test]
fn ext_maps_map_with_keys() {
    let mut vm = build_vm_ext();
    let elems = as_tuple(&run_ext(&mut vm, "maps_map_with_keys"));
    assert_eq!(as_int(&elems[0]), 2, "key passed to fun");
    assert_eq!(as_int(&elems[1]), 20, "value passed to fun");
}

#[test]
fn ext_maps_map_large() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "maps_map_large")), 1000);
}

#[test]
fn ext_maps_filter_large() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "maps_filter_large")), 500);
}

#[test]
fn ext_maps_fold_large() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "maps_fold_large")), 500_500);
}

#[test]
fn ext_maps_fold_keys() {
    let mut vm = build_vm_ext();
    assert_eq!(
        list_to_vec(&run_ext(&mut vm, "maps_fold_keys")),
        vec![1, 2, 3],
        "maps:fold visits every key"
    );
}

#[test]
fn ext_maps_foreach_ok() {
    let mut vm = build_vm_ext();
    assert_eq!(as_atom(&run_ext(&mut vm, "maps_foreach_ok")), "ok");
}

/// Read a proper list of `{Int, Int}` tuples.
fn list_to_vec_int_pairs(t: &dreamvm_term::Term) -> Vec<(i64, i64)> {
    let mut v = Vec::new();
    let mut cur = t;
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                let e = as_tuple(h);
                v.push((as_int(&e[0]), as_int(&e[1])));
                cur = tl;
            }
            other => panic!("expected proper list of {{Int, Int}}, got {other:?}"),
        }
    }
    v
}

#[test]
fn ext_maps_filtermap_keep_double() {
    let mut vm = build_vm_ext();
    let result = run_ext(&mut vm, "maps_filtermap_keep_double");
    assert_eq!(
        list_to_vec_int_pairs(&result),
        vec![(2, 40), (3, 60)],
        "filtermap keeps V>10 entries doubled, dropped otherwise"
    );
}

// --- maps native intercepts: update_with arms ---

#[test]
fn ext_maps_update_with3_present() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_int(&run_ext(&mut vm, "maps_update_with3_present")),
        101,
        "update_with/3 applies the fun to a present key"
    );
}

#[test]
fn ext_maps_update_with4_present() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_int(&run_ext(&mut vm, "maps_update_with4_present")),
        50,
        "update_with/4 applies the fun (default ignored) on a present key"
    );
}

#[test]
fn ext_maps_update_with4_absent_default() {
    let mut vm = build_vm_ext();
    assert_eq!(
        as_int(&run_ext(&mut vm, "maps_update_with4_absent_default")),
        42,
        "update_with/4 inserts the default on an absent key (fun NOT called)"
    );
}

#[test]
fn ext_maps_merge_with_empty() {
    let mut vm = build_vm_ext();
    assert_eq!(as_int(&run_ext(&mut vm, "maps_merge_with_empty")), 0);
}

// --- maps: fun RAISES / WRONG SHAPE / bad key ---

#[test]
fn ext_maps_map_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "maps_map_raise"), "error", "boom");
}

#[test]
fn ext_maps_fold_throw() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "maps_fold_throw"), "throw", "stop");
}

#[test]
fn ext_maps_foreach_exit() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "maps_foreach_exit"), "exit", "bye");
}

#[test]
fn ext_maps_filter_case_clause() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(
        &run_ext(&mut vm, "maps_filter_case_clause"),
        "case_clause",
        "not_bool",
    );
}

#[test]
fn ext_maps_filtermap_case_clause() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(
        &run_ext(&mut vm, "maps_filtermap_case_clause"),
        "case_clause",
        "bad",
    );
}

#[test]
fn ext_maps_update_with3_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(
        &run_ext(&mut vm, "maps_update_with3_raise"),
        "error",
        "boom",
    );
}

/// update_with/3 on an absent key raises error:{badkey, K} (fun never called).
#[test]
fn ext_maps_update_with3_badkey() {
    let mut vm = build_vm_ext();
    assert_caught_tagged(&run_ext(&mut vm, "maps_update_with3_badkey"), "badkey", "z");
}

#[test]
fn ext_maps_merge_with_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(&run_ext(&mut vm, "maps_merge_with_raise"), "error", "boom");
}

#[test]
fn ext_maps_intersect_with_raise() {
    let mut vm = build_vm_ext();
    assert_caught_atom(
        &run_ext(&mut vm, "maps_intersect_with_raise"),
        "error",
        "boom",
    );
}
