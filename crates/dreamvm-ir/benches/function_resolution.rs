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
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets, PortableModuleAtomImage};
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
    functions: &[(AtomIndex, u32, Label)],
    labels: &LabelOffsets,
) -> FxHashMap<(AtomIndex, u32), usize> {
    let mut index = FxHashMap::default();
    index.reserve(functions.len());
    for (name, arity, entry) in functions {
        if let Some(&entry) = labels.get(entry) {
            index.entry((name.clone(), *arity)).or_insert(entry);
        }
    }
    index
}

fn resolution(c: &mut Criterion) {
    let module_name = "resolution_bench".parse::<Atom>().unwrap();
    let mut canonical_functions = Vec::with_capacity(FUNCTION_COUNT as usize);
    let mut owned_functions = Vec::with_capacity(FUNCTION_COUNT as usize);
    let mut labels = LabelOffsets::new();
    let mut baseline = FxHashMap::default();
    for index in 0..FUNCTION_COUNT {
        let canonical = format!("function_{index}").parse::<Atom>().unwrap();
        let name = atom(canonical.as_str(), index + 1);
        let label = Label(index + 1);
        labels.insert(label, index as usize);
        canonical_functions.push(canonical);
        owned_functions.push((name.clone(), index % 4, label));
        baseline.insert((name, index % 4), index as usize);
    }

    let atom_image = PortableModuleAtomImage::new(
        std::iter::once(module_name.clone())
            .chain(canonical_functions.iter().cloned())
            .collect(),
    )
    .expect("benchmark atom image is unique");
    let module_locus = atom_image
        .locus_of(&module_name)
        .expect("module name belongs to the benchmark image");
    let functions = canonical_functions
        .iter()
        .enumerate()
        .map(|(index, name)| FunctionIr {
            name: atom_image
                .locus_of(name)
                .expect("function belongs to the benchmark image"),
            arity: index as u32 % 4,
            entry: Label(index as u32 + 1),
        })
        .collect::<Vec<_>>();
    let module = DreamModule::with_defaults(
        atom_image.clone(),
        module_locus,
        functions.clone(),
        vec![],
        labels.clone(),
    );
    let target = "function_255".parse::<Atom>().unwrap();
    let owned_target = atom(target.as_str(), FUNCTION_COUNT + 100);
    let arity = 255 % 4;
    assert_eq!(module.resolve_function(&target, arity), Some(255));
    let missing = "missing_function".parse::<Atom>().unwrap();
    let owned_missing = atom(missing.as_str(), FUNCTION_COUNT + 101);

    let mut group = c.benchmark_group("function_resolution");
    group.bench_function("steady_hit/owned_clone_std", |b| {
        b.iter(|| {
            black_box(
                baseline
                    .get(&(black_box(&owned_target).clone(), black_box(arity)))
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
                    .get(&(black_box(&owned_missing).clone(), black_box(arity)))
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
            let index = build_owned_index(black_box(&owned_functions), black_box(&labels));
            black_box(
                index
                    .get(&(black_box(&owned_target).clone(), black_box(arity)))
                    .copied(),
            )
        })
    });
    group.bench_function("lazy_first_hit/borrowed_hashbrown", |b| {
        b.iter_batched(
            || {
                DreamModule::with_defaults(
                    atom_image.clone(),
                    module_locus,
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
