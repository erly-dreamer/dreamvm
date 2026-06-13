//! Higher-order BIF differential oracle test (ADR 0008).
//!
//! Exercises 22 entries across `lists:map/2`, `lists:foldl/3`, `lists:foldr/3`,
//! `lists:filter/2`, `lists:foreach/2`, `lists:filtermap/2`, `lists:all/2`,
//! `lists:any/2`, `maps:map/2`, `maps:filter/2`, and `maps:fold/3`.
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
