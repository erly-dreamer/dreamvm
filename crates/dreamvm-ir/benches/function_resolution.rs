//! Steady-state and lazy-build function-resolution cost.
//!
//! The retained baseline is the former lookup shape: construct an owned
//! `(AtomIndex, arity)` query by cloning the Arc-backed atom. The production
//! resolver hashes a borrowed query against the same owned key semantics.
//! The end-to-end comparison therefore includes both changes at the boundary:
//! the old standard-library Fx map and the new `hashbrown` Fx map.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets};
use dreamvm_term::AtomIndex;
use erly_symbols::Atom;
use rustc_hash::FxHashMap;

const FUNCTION_COUNT: u32 = 256;

fn atom(name: &str, index: u32) -> AtomIndex {
    AtomIndex::pack(
        name.parse::<Atom>().expect("benchmark atom is valid"),
        index,
        0,
    )
}

fn build_owned_index(
    functions: &[FunctionIr],
    labels: &LabelOffsets,
) -> FxHashMap<(AtomIndex, u32), usize> {
    let mut index = FxHashMap::default();
    index.reserve(functions.len());
    for function in functions {
        if let Some(&entry) = labels.get(&function.entry) {
            index
                .entry((function.name.clone(), function.arity))
                .or_insert(entry);
        }
    }
    index
}

fn resolution(c: &mut Criterion) {
    let mut functions = Vec::with_capacity(FUNCTION_COUNT as usize);
    let mut labels = LabelOffsets::new();
    let mut baseline = FxHashMap::default();
    for index in 0..FUNCTION_COUNT {
        let name = atom(&format!("function_{index}"), index + 1);
        let label = Label(index + 1);
        labels.insert(label, index as usize);
        functions.push(FunctionIr {
            name: name.clone(),
            arity: index % 4,
            entry: label,
        });
        baseline.insert((name, index % 4), index as usize);
    }

    let module_name = atom("resolution_bench", 0);
    let module = DreamModule::with_defaults(
        module_name.clone(),
        functions.clone(),
        vec![],
        labels.clone(),
    );
    let target = atom("function_255", FUNCTION_COUNT + 100);
    let arity = 255 % 4;
    assert_eq!(module.resolve_function(&target, arity), Some(255));
    let missing = atom("missing_function", FUNCTION_COUNT + 101);

    let mut group = c.benchmark_group("function_resolution");
    group.bench_function("steady_hit/owned_clone_std", |b| {
        b.iter(|| {
            black_box(
                baseline
                    .get(&(black_box(&target).clone(), black_box(arity)))
                    .copied(),
            )
        })
    });
    group.bench_function("steady_hit/borrowed_hashbrown", |b| {
        b.iter(|| {
            black_box(black_box(&module).resolve_function(black_box(&target), black_box(arity)))
        })
    });
    group.bench_function("steady_miss/owned_clone_std", |b| {
        b.iter(|| {
            black_box(
                baseline
                    .get(&(black_box(&missing).clone(), black_box(arity)))
                    .copied(),
            )
        })
    });
    group.bench_function("steady_miss/borrowed_hashbrown", |b| {
        b.iter(|| {
            black_box(black_box(&module).resolve_function(black_box(&missing), black_box(arity)))
        })
    });
    group.bench_function("lazy_first_hit/owned_clone_std", |b| {
        b.iter(|| {
            let index = build_owned_index(black_box(&functions), black_box(&labels));
            black_box(
                index
                    .get(&(black_box(&target).clone(), black_box(arity)))
                    .copied(),
            )
        })
    });
    group.bench_function("lazy_first_hit/borrowed_hashbrown", |b| {
        b.iter_batched(
            || {
                DreamModule::with_defaults(
                    module_name.clone(),
                    functions.clone(),
                    vec![],
                    labels.clone(),
                )
            },
            |fresh_module| {
                black_box(fresh_module.resolve_function(black_box(&target), black_box(arity)))
            },
            BatchSize::SmallInput,
        )
    });
    group.finish();
}

criterion_group!(benches, resolution);
criterion_main!(benches);
