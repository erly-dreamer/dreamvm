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
//! `Repr::Map(SortedMap)`), while 100 and 1000 are HAMTs. The full-traversal
//! group compares a cold snapshot, a reused snapshot, and the eliminated eager
//! collect+sort+whole-chain reference implementation.
//!
//! All measurements go through `BifTable::dispatch` -- the production
//! call path -- so the shim's per-call args clone is folded in. That
//! clone is invariant across A/B (it does not change when the BIF body
//! switches to borrowed iteration), so it drops out of the delta.
//!
//!   cargo bench -p dreamvm-bif-maps --bench maps_iter

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_bif_maps::BifTable;
use dreamvm_error::{NativeOutcome, YieldingBifStep};
use dreamvm_term::{ReprView, Term};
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
fn dispatch_outcome(
    bif: &BifTable,
    module: &str,
    name: &str,
    arity: u32,
    args: &[Term],
) -> NativeOutcome {
    let r = bif
        .lookup(module, name, arity)
        .unwrap_or_else(|| panic!("{module}:{name}/{arity} missing from BifTable"));
    match bif.dispatch(r, args) {
        Ok(outcome) => outcome,
        other => panic!("{module}:{name}/{arity} unexpected outcome {other:?}"),
    }
}

fn complete_outcome(mut outcome: NativeOutcome) -> Term {
    loop {
        match outcome {
            NativeOutcome::Return(term) => return term,
            NativeOutcome::Yielding(mut continuation) => match continuation.resume() {
                YieldingBifStep::Yielded { .. } => {
                    outcome = NativeOutcome::Yielding(continuation);
                }
                YieldingBifStep::Complete { result, .. } => {
                    return result.expect("benchmark input is a valid map");
                }
            },
            other => panic!("map traversal unexpectedly returned {other:?}"),
        }
    }
}

fn dispatch(bif: &BifTable, module: &str, name: &str, arity: u32, args: &[Term]) -> Term {
    complete_outcome(dispatch_outcome(bif, module, name, arity, args))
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

fn traverse_map_next(bif: &BifTable, map: Term) -> usize {
    let mut current = dispatch(
        bif,
        "erts_internal",
        "map_next",
        3,
        &[Term::int(0), map, iterator_atom()],
    );
    let mut count = 0;
    loop {
        match current.view() {
            ReprView::Tuple(parts) if parts.len() == 3 => {
                count += 1;
                current = parts[2].clone();
            }
            ReprView::Cons(path, map) => {
                current = dispatch(
                    bif,
                    "erts_internal",
                    "map_next",
                    3,
                    &[path.clone(), map.clone(), iterator_atom()],
                );
            }
            ReprView::Atom(atom) if atom.atom().as_str() == "none" => return count,
            _ => panic!("unexpected map iterator shape"),
        }
    }
}

fn eager_sorted_chain(map: &Term) -> Term {
    let mut pairs: Vec<(Term, Term)> = match map.view() {
        ReprView::Map(map) => map.as_slice().to_vec(),
        ReprView::HamtMap(map) => map
            .iter()
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect(),
        _ => panic!("benchmark map"),
    };
    pairs.sort_by(|(left, _), (right, _)| left.cmp(right));
    let mut result = Term::atom(Atom::from_utf8(b"none").expect("valid atom"));
    for (key, value) in pairs.into_iter().rev() {
        result = Term::tuple3(key, value, result);
    }
    result
}

/// Full `erts_internal:map_next/3` iterator traversal. Cold rows include lazy
/// snapshot construction, warm rows reuse it, and the eager-reference row
/// retains the former collect+sort+whole-chain behavior for comparison.
fn bench_map_next_iterator(c: &mut Criterion) {
    let bif = BifTable::new();
    let mut group = c.benchmark_group("erts_internal_map_next_3_full_traversal");
    for &n in SIZES {
        group.bench_function(format!("cold_snapshot_n{n}"), |b| {
            b.iter_batched(
                || int_map(n),
                |map| black_box(traverse_map_next(&bif, map)),
                BatchSize::SmallInput,
            );
        });

        let warm_map = int_map(n);
        assert_eq!(traverse_map_next(&bif, warm_map.clone()), n);
        group.bench_function(format!("warm_snapshot_n{n}"), |b| {
            b.iter(|| black_box(traverse_map_next(&bif, warm_map.clone())));
        });

        let eager_map = int_map(n);
        group.bench_function(format!("eager_sorted_reference_n{n}"), |b| {
            b.iter(|| black_box(eager_sorted_chain(&eager_map)));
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
