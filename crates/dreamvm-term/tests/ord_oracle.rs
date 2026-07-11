//! Differential oracle for `OffHeapTerm: Ord` -- the universal EXACT term order
//! exposed on the owned term shape (v0.8 B6 term services).
//!
//! The design (`docs/rust-interop/02-terms-and-codec.md`, "Term services") names
//! this "the one comparator where silent divergence would poison differential
//! tests," so the oracle is non-negotiable: a mixed-type term set sorted with the
//! new `Ord` must agree with the `mise.toml`-pinned reference, **OTP 29.0.1**,
//! captured via `escript`:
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
//! These are not aspirational values: they are what OTP-29.0.1 actually returned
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

/// The OTP-29.0.1 golden order, rebuilt term-by-term in the exact sequence the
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

/// Sorting a scrambled mixed-type set with `OffHeapTerm: Ord` reproduces OTP's
/// `lists:sort/1` == `ets:ordered_set` iteration order across the whole rank
/// ladder (numbers < atoms < tuples < maps < nil < lists < binaries) and the
/// within-rank trap cases (int-vs-float by value, atom-by-name, tuple
/// arity-then-elements, map size-then-key-then-value, nested lists).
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

    scrambled.sort();

    let got: Vec<Term> = scrambled.iter().map(|o| o.as_term().clone()).collect();
    assert_eq!(
        got, golden,
        "OffHeapTerm::cmp must reproduce OTP 29.0.1 lists:sort/1 order exactly"
    );
}

/// Map ordering is by SIZE first: an empty map, a size-1 map, a size-2 map, and
/// a 34-key map (large enough to be a HAMT internally) sort strictly by size.
/// OTP 29.0.1: `lists:sort([#{a=>1,b=>2}, #{a=>1}, Big34, #{}])`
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
