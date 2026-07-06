// Criterion benchmark: AtomTable intern / lookup throughput.
//
// PURPOSE -- measurement rig for the atom-table hot path. The atom table is
// hit on every atom literal in executed bytecode, every function name, every
// record tag, so its intern/lookup cost is a systemic floor on VM throughput.
// This rig isolates that cost below the BIF dispatch layer.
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
// DISCIPLINE: drives the real AtomTable over constructed ASCII names (no .beam
// needed: the cost being measured is the hash + shard lookup, below the loader).
//
// HOW TO READ IT: run `cargo bench -p dreamvm-atom-table --bench intern`.
// Compare before/after a hasher change; the existing-path number is the one
// that moves when the per-lookup hash cost changes.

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
    // Each iteration interns a fresh batch of distinct names so the slow path
    // (write lock + insert) runs every time. We rebuild the table per iter to
    // keep the name set distinct; the timed body is the intern loop only.
    let batch: Vec<String> = (0..1_024).map(|i| format!("fresh_atom_{i:07}")).collect();
    c.bench_function("intern_new/1024", |b| {
        b.iter_batched(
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
