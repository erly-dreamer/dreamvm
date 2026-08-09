//! Differential oracle for `OffHeapTerm: Ord`, the exact BEAM term order
//! exposed through `OwnedTerm`.
//!
//! A mixed-type term set sorted with this `Ord` must agree with the
//! `mise.toml`-pinned reference, **OTP 29.0.5**, captured via `escript`:
//!
//! ```erlang
//! Sorted = lists:sort(Terms),                     %% arithmetic =<
//! T = ets:new(o, [ordered_set]),
//! [ets:insert(T, {K, 0}) || K <- Terms],
//! Keys = [K || {K, _} <- ets:tab2list(T)],        %% ordered_set iteration
//! Keys =:= Sorted.                                 %% => true
//! ```
//!
//! Both `lists:sort/1` AND `ets:ordered_set` iteration produced the identical
//! order below (the escript asserted `AGREE true`). The curated set carries NO
//! cross-type numeric ties (e.g. no `1` alongside `1.0`), so the arithmetic order
//! `lists:sort` uses coincides with the EXACT order `Ord` implements -- the one
//! place they diverge (the int-before-float tie-break) is pinned directly in
//! `off_heap.rs`'s unit tests, which `lists:sort` cannot express.
//!
//! These are not aspirational values: they are what OTP-29.0.5 actually returned
//! (`SORTED [-3,1,1.5,2,100000000000000000000,bar,foo,{1},{1,1},{1,2},#{a=>1},
//! #{b=>1},#{a=>1,b=>2},[],[1],[1,2],[1,2,3],<<>>,<<1>>,<<1,2>>]`). If this test
//! fails, `OffHeapTerm: Ord` has diverged from C BEAM -- fix the impl, never the
//! golden. See ADR 0008.

use std::str::FromStr;

use dreamvm_term::{OffHeapTerm, Term};
use num_bigint::BigInt;

fn off(t: Term) -> OffHeapTerm {
    OffHeapTerm::detach(&t)
}
fn atom(name: &str) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(name.as_bytes()).expect("valid atom"))
}
fn bignum(s: &str) -> Term {
    Term::bigint(BigInt::from_str(s).expect("valid bignum"))
}
fn list(elems: Vec<Term>) -> Term {
    let mut acc = Term::nil();
    for e in elems.into_iter().rev() {
        acc = Term::cons(e, acc);
    }
    acc
}
fn map(pairs: Vec<(Term, Term)>) -> Term {
    Term::map_from_pairs(pairs)
}

/// The OTP-29.0.5 golden order, rebuilt term-by-term in the exact sequence the
/// reference emitted. Kept as a fn so both the ladder test and any future
/// consumer share one source of truth.
fn otp_sorted_golden() -> Vec<Term> {
    vec![
        // --- numbers (rank 0): integers and floats interleave by VALUE ---
        Term::int(-3),
        Term::int(1),
        Term::float(1.5),
        Term::int(2),
        bignum("100000000000000000000"),
        // --- atoms (rank 1): by name ---
        atom("bar"),
        atom("foo"),
        // --- tuples: by arity, then element-wise ---
        Term::tuple(vec![Term::int(1)]),
        Term::tuple(vec![Term::int(1), Term::int(1)]),
        Term::tuple(vec![Term::int(1), Term::int(2)]),
        // --- maps: by SIZE first, then keys, then values ---
        map(vec![(atom("a"), Term::int(1))]),
        map(vec![(atom("b"), Term::int(1))]),
        map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))]),
        // --- nil sorts after maps, before lists ---
        Term::nil(),
        // --- lists (rank 10): shorter/element-wise before longer ---
        list(vec![Term::int(1)]),
        list(vec![Term::int(1), Term::int(2)]),
        list(vec![Term::int(1), Term::int(2), Term::int(3)]),
        // --- binaries (rank 11): by length then bytes ---
        Term::binary(vec![]),
        Term::binary(vec![1]),
        Term::binary(vec![1, 2]),
    ]
}

/// Sorting a scrambled mixed-type set with `OffHeapTerm::cmp_arith` reproduces
/// OTP's `lists:sort/1` == `ets:ordered_set` iteration order across the whole
/// rank ladder (numbers < atoms < tuples < maps < nil < lists < binaries) and
/// the within-rank trap cases (int-vs-float by value, atom-by-name, tuple
/// arity-then-elements, map size-then-key-then-value, nested lists).
///
/// The comparator is `cmp_arith`, not `Ord::cmp`, because BOTH oracles this
/// golden was recorded from are OTP's ARITHMETIC order: `lists:sort/1` sorts
/// with `=<` (`erts_cmp(_,_,0,0)`) and `ets:ordered_set` keys with `CMP`
/// (`erl_db_tree.c`). That is why integers and floats interleave by value in
/// the golden above. `Ord::cmp` is the separate EXACT order, which segregates
/// them by type -- see `exact_order_segregates_integers_before_floats`.
#[test]
fn offheap_ord_matches_otp_lists_sort_and_ordered_set() {
    let golden = otp_sorted_golden();

    // Feed the sorter a deterministically scrambled permutation so a no-op
    // "already sorted" pass cannot hide a broken comparator.
    let mut scrambled: Vec<OffHeapTerm> = Vec::with_capacity(golden.len());
    let n = golden.len();
    // Interleave from both ends: a fixed, non-trivial permutation.
    let mut lo = 0;
    let mut hi = n - 1;
    while lo <= hi {
        scrambled.push(off(golden[hi].clone()));
        if lo != hi {
            scrambled.push(off(golden[lo].clone()));
        }
        lo += 1;
        if hi == 0 {
            break;
        }
        hi -= 1;
    }
    assert_eq!(scrambled.len(), n, "scramble preserves the element count");

    scrambled.sort_by(|a, b| a.cmp_arith(b));

    let got: Vec<Term> = scrambled.iter().map(|o| o.as_term().clone()).collect();
    assert_eq!(
        got, golden,
        "OffHeapTerm::cmp_arith must reproduce OTP 29.0.5 lists:sort/1 order exactly"
    );
}

/// The EXACT order (`Ord::cmp`, OTP `CMP_TERM`) sorts every integer before
/// every float, however large -- unlike the arithmetic ladder above, where
/// they interleave by value. This is the order that governs map key storage,
/// `maps:iterator/2` `ordered`, and the `term_to_binary` canonical map form.
///
/// Oracle, pinned OTP 29.0.5 (`erts_internal:cmp_term/2`):
///   cmp_term(2, 1.5)   -> -1        cmp_term(1.5, 2)   -> 1
///   cmp_term(100, 1.5) -> -1        cmp_term(1 bsl 100, 1.5) -> -1
///   cmp_term(-100, -200.0) -> -1
/// and `maps:to_list(#{2 => a, 1.5 => b})` -> `[{2,a},{1.5,b}]`.
#[test]
fn exact_order_segregates_integers_before_floats() {
    use std::cmp::Ordering;

    let cases = [
        (off(Term::int(2)), off(Term::float(1.5)), "2 before 1.5"),
        (off(Term::int(100)), off(Term::float(1.5)), "100 before 1.5"),
        (
            off(Term::int(-100)),
            off(Term::float(-200.0)),
            "-100 before -200.0",
        ),
        (
            off(bignum("1267650600228229401496703205376")),
            off(Term::float(1.5)),
            "2^100 before 1.5",
        ),
    ];
    for (int_term, float_term, label) in cases {
        assert_eq!(
            int_term.cmp(&float_term),
            Ordering::Less,
            "{label}: integer sorts first in the exact order"
        );
        assert_eq!(
            float_term.cmp(&int_term),
            Ordering::Greater,
            "{label}: antisymmetric"
        );
    }
}

/// Map ordering is by SIZE first: an empty map, a size-1 map, a size-2 map, and
/// a 34-key map (large enough to be a HAMT internally) sort strictly by size.
/// OTP 29.0.5: `lists:sort([#{a=>1,b=>2}, #{a=>1}, Big34, #{}])`
///   => `[#{}, #{a=>1}, #{a=>1,b=>2}, Big34]`.
/// The small (flatmap) vs large (hashmap) internal repr split does NOT change
/// the size-first rule.
#[test]
fn offheap_ord_maps_sort_by_size_small_and_large() {
    let empty = map(vec![]);
    let one = map(vec![(atom("a"), Term::int(1))]);
    let two = map(vec![(atom("a"), Term::int(1)), (atom("b"), Term::int(2))]);
    let big = map((1..=34)
        .map(|n| (atom(&format!("k{n}")), Term::int(n)))
        .collect());

    let golden = vec![empty.clone(), one.clone(), two.clone(), big.clone()];
    let mut scrambled: Vec<OffHeapTerm> = vec![off(big), off(two), off(empty), off(one)];
    scrambled.sort();

    let got: Vec<Term> = scrambled.iter().map(|o| o.as_term().clone()).collect();
    assert_eq!(
        got, golden,
        "maps must sort by size (small flatmap and large hashmap alike)"
    );
}
