//! Steady-state and lazy-build function-resolution cost.
//!
//! `resolve_function` hashes a borrowed `(Atom, arity)` query against the
//! module's lazily built function index; the arms cover a hit, a miss, and the
//! first hit that pays for building the index.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_ir::{DreamModule, FunctionIr, Label, LabelOffsets, PortableModuleAtomImage};
use erly_symbols::Atom;

const FUNCTION_COUNT: u32 = 256;

fn resolution(c: &mut Criterion) {
    let module_name = "resolution_bench".parse::<Atom>().unwrap();
    let mut canonical_functions = Vec::with_capacity(FUNCTION_COUNT as usize);
    let mut labels = LabelOffsets::new();
    for index in 0..FUNCTION_COUNT {
        let canonical = format!("function_{index}").parse::<Atom>().unwrap();
        let label = Label(index + 1);
        labels.insert(label, index as usize);
        canonical_functions.push(canonical);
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
    let arity = 255 % 4;
    assert_eq!(module.resolve_function(&target, arity), Some(255));
    let missing = "missing_function".parse::<Atom>().unwrap();

    let mut group = c.benchmark_group("function_resolution");
    group.bench_function("steady_hit", |b| {
        b.iter(|| {
            black_box(black_box(&module).resolve_function(black_box(&target), black_box(arity)))
        })
    });
    group.bench_function("steady_miss", |b| {
        b.iter(|| {
            black_box(black_box(&module).resolve_function(black_box(&missing), black_box(arity)))
        })
    });
    group.bench_function("lazy_first_hit", |b| {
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
