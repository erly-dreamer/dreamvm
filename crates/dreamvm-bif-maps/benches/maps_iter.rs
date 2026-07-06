//! Criterion bench for the hot `maps:*` iteration BIFs.
//!
//! Perf lever: borrowed / streaming iteration in the maps hot BIFs,
//! mirroring the lists wave-1 borrow pass. Measures `maps:keys/1`,
//! `maps:values/1`, `maps:to_list/1`, the `erts_internal:map_next/3`
//! iterator-protocol primitive (the path `maps:fold/3` / `map/2` /
//! `filter/2` / `filtermap/2` lower to via `maps.beam`), and the
//! `maps:from_list/1` builder across realistic sizes (10/100/1000).
//!
//! Sizes span BOTH map representations: 10 is a flatmap (<=32 entries,
//! `Repr::Map(SortedMap)`), 100 and 1000 are HAMTs (>32 entries,
//! `Repr::HamtMap`). The HAMT rows also pay the `as_map` collect+sort,
//! which is invariant across A/B (the lever does not change the sort
//! policy) and drops out of the delta; the per-entry cons-build cost is
//! the signal.
//!
//! All measurements go through `BifTable::dispatch` -- the production
//! call path -- so the shim's per-call args clone is folded in. That
//! clone is invariant across A/B (it does not change when the BIF body
//! switches to borrowed iteration), so it drops out of the delta.
//!
//!   cargo bench -p dreamvm-bif-maps --bench maps_iter

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_bif_maps::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_term::Term;
use erly_symbols::Atom;

/// Build a map of `n` entries `{i => i*10}` keyed by small ints.
///
/// `map_from_pairs` promotes to `Repr::HamtMap` above 32 entries
/// (`MAP_SMALL_MAP_LIMIT`), so `n=10` is a flatmap and `n=100`/`1000`
/// are HAMTs. Verifies the expected shape so the bench labels stay
/// honest.
fn int_map(n: usize) -> Term {
    let pairs: Vec<(Term, Term)> = (0..n as i64)
        .map(|i| (Term::int(i), Term::int(i * 10)))
        .collect();
    let m = Term::map_from_pairs(pairs);
    let _shape = match m.view() {
        dreamvm_term::ReprView::Map(_) => "flatmap",
        dreamvm_term::ReprView::HamtMap(_) => "hamt",
        _ => panic!("unexpected map shape"),
    };
    m
}

/// Build a list of `n` 2-tuples `[{K_i, V_i}, ...]` for `maps:from_list/1`.
fn kv_tuple_list(n: usize) -> Term {
    let mut tail = Term::nil();
    for i in (0..n as i64).rev() {
        let tup = Term::tuple(vec![Term::int(i), Term::int(i * 10)]);
        tail = Term::cons(tup, tail);
    }
    tail
}

fn iterator_atom() -> Term {
    Term::atom(Atom::from_utf8(b"iterator").expect("iterator is a valid atom"))
}

/// Dispatch a `maps:` / `erts_internal:` BIF and panic on anything but a
/// normal return. The iteration BIFs never trap and never raise on these
/// well-formed inputs.
fn dispatch(bif: &BifTable, module: &str, name: &str, arity: u32, args: &[Term]) -> Term {
    let r = bif
        .lookup(module, name, arity)
        .unwrap_or_else(|| panic!("{module}:{name}/{arity} missing from BifTable"));
    match bif.dispatch(r, args) {
        Ok(NativeOutcome::Return(t)) => t,
        other => panic!("{module}:{name}/{arity} unexpected outcome {other:?}"),
    }
}

const SIZES: &[usize] = &[10, 100, 1000];

fn bench_keys(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("maps_keys_1");
    for &n in SIZES {
        let map = int_map(n);
        let args = vec![map.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "maps", "keys", 1, black_box(&args))));
        });
    }
    group.finish();
}

fn bench_values(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("maps_values_1");
    for &n in SIZES {
        let map = int_map(n);
        let args = vec![map.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "maps", "values", 1, black_box(&args))));
        });
    }
    group.finish();
}

fn bench_to_list(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("maps_to_list_1");
    for &n in SIZES {
        let map = int_map(n);
        let args = vec![map.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "maps", "to_list", 1, black_box(&args))));
        });
    }
    group.finish();
}

/// `erts_internal:map_next/3` iterator-mode over the whole map: emits the
/// nested `{K, V, Next}` chain in one call (DREAM's flatmap/HAMT both
/// emit the whole slice at once). This is the primitive `maps:fold/3`,
/// `map/2`, `filter/2`, `filtermap/2`, and `foreach/2` lower to via
/// `maps.beam`'s user-module body. The per-entry tuple + cons-build
/// allocation is the lever target.
fn bench_map_next_iterator(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("erts_internal_map_next_3_iterator");
    let mode = iterator_atom();
    for &n in SIZES {
        let map = int_map(n);
        let args = vec![Term::int(0), map.clone(), mode.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| {
                black_box(dispatch(
                    &bif,
                    "erts_internal",
                    "map_next",
                    3,
                    black_box(&args),
                ))
            });
        });
    }
    group.finish();
}

/// `erts_internal:map_next/3` list-mode: prepends `[{K,V},...]` onto an
/// accumulator list (the shape `maps:to_list/1`'s iterator lowering uses).
fn bench_map_next_list(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("erts_internal_map_next_3_list");
    let mode = Term::nil();
    for &n in SIZES {
        let map = int_map(n);
        let args = vec![Term::int(0), map.clone(), mode.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| {
                black_box(dispatch(
                    &bif,
                    "erts_internal",
                    "map_next",
                    3,
                    black_box(&args),
                ))
            });
        });
    }
    group.finish();
}

fn bench_from_list(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("maps_from_list_1");
    for &n in SIZES {
        let list = kv_tuple_list(n);
        let args = vec![list.clone()];
        group.bench_function(format!("n{n}"), |b| {
            b.iter(|| black_box(dispatch(&bif, "maps", "from_list", 1, black_box(&args))));
        });
    }
    group.finish();
}

criterion_group!(
    benches,
    bench_keys,
    bench_values,
    bench_to_list,
    bench_map_next_iterator,
    bench_map_next_list,
    bench_from_list,
);
criterion_main!(benches);
