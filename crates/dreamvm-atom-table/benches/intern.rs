// Criterion benchmarks for atom admission and lookup.
//
// Cases:
//   intern_existing -- repeated intern of names already in the table. This is
//                      the steady-state hot path (the read-lock +
//                      by_name.get + return); measures the hash + lookup cost
//                      that dominates real workloads where atoms recur.
//   intern_new      -- first-time interning of distinct names. The slow path
//                      (write lock + Arc alloc + insert). Fewer cycles in
//                      steady state but exercises allocation + hashmap grow.
//   existing_lookup -- existing()/1 read-only existence check (no insert).
//
// Run with `cargo bench -p dreamvm-atom-table --bench intern`. Constructed
// ASCII names are appropriate here because the measured work is below the
// loader: hashing, shard locking, registry admission, and lookup.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;

/// Build a table pre-populated with `n` distinct atoms, returning the names so
/// the caller can drive the existing-atom hot path.
fn populated(n: usize) -> (AtomTable, Vec<String>) {
    let table = AtomTable::default();
    let names: Vec<String> = (0..n).map(|i| format!("atom_{i:06}")).collect();
    for name in &names {
        table.intern(name).expect("intern must succeed");
    }
    (table, names)
}

fn bench_intern_existing(c: &mut Criterion) {
    let (table, names) = populated(4_096);
    c.bench_function("intern_existing/4096", |b| {
        b.iter(|| {
            let mut acc = 0u64;
            for name in &names {
                let idx = table.intern(name).expect("intern ok");
                acc = acc.wrapping_add(idx.index() as u64);
            }
            black_box(acc);
        })
    });
}

fn bench_intern_new(c: &mut Criterion) {
    // Each iteration admits the batch into a fresh VM table, so the VM slow
    // path runs every time. Canonical process-registry identities are reused
    // after warmup. Setup and populated-table destruction are outside timing.
    let batch: Vec<String> = (0..1_024).map(|i| format!("fresh_atom_{i:07}")).collect();
    c.bench_function("intern_new/1024", |b| {
        b.iter_batched_ref(
            AtomTable::default,
            |table| {
                let mut acc = 0u64;
                for name in &batch {
                    let idx = table.intern(name).expect("intern ok");
                    acc = acc.wrapping_add(idx.index() as u64);
                }
                black_box(acc);
            },
            criterion::BatchSize::SmallInput,
        )
    });
}

fn bench_existing_lookup(c: &mut Criterion) {
    let (table, names) = populated(4_096);
    c.bench_function("existing_lookup/4096", |b| {
        b.iter(|| {
            let mut acc = 0u32;
            for name in &names {
                if let Some(idx) = table.existing(name) {
                    acc = acc.wrapping_add(idx.index());
                }
            }
            black_box(acc);
        })
    });
}

criterion_group!(
    benches,
    bench_intern_existing,
    bench_intern_new,
    bench_existing_lookup,
);
criterion_main!(benches);
