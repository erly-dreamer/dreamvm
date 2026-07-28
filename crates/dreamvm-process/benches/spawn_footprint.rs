//! Spawn-footprint microbench: the per-process cost of `Process::new`.
//!
//! This isolates the per-spawn cost attributable to the `Process` struct itself:
//! heap allocation + PID assignment + the zeroing/initialisation of every inline
//! field (collections, flags, status, ...). It is the sans-io spine of `spawn`,
//! with no scheduler enqueue, no interpreter entry, and no `.beam` execution.
//!
//! The bench allocates a batch of N processes, then drops them. The throughput
//! element is one process. Use this to A/B structural changes to the `Process`
//! layout (e.g. hoisting cold fields behind a lazily-allocated rare-state box).
//!
//! `bench_spawn_defaults_get` isolates the `SpawnDefaultsStore::get` read path --
//! one load per spawn, formerly a `Mutex::lock`, now a lock-free `ArcSwap`
//! load. The whole-`Process::new` bench above is dominated by heap alloc +
//! field zeroing, so a Mutex->ArcSwap swap can hide in the noise band there
//! even when the read-path cost itself dropped substantially (measured-null on
//! the wall-clock, real win on the isolated read). This focused bench makes
//! the per-`get` cost legible for A/B.
//!
//! Run with `--features unsafe-arena` to measure the shipped (flip-ON) path.

use std::hint::black_box;
use std::sync::Arc;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_process::{Process, ProcessTable, SpawnDefaultsStore, SpawnOpts};
use dreamvm_term::VmIdentityDomain;

fn make_process(domain: &VmIdentityDomain, seq: u32) -> Process {
    let pid = domain
        .mint_pid(1, seq)
        .expect("benchmark pid fields are valid");
    Process::new(domain.clone(), pid, SpawnOpts::default())
}

/// Allocate a batch of N fresh processes (drop happens implicitly via
/// `iter_batched`'s teardown of the returned Vec).
fn bench_spawn_footprint(c: &mut Criterion) {
    let mut group = c.benchmark_group("spawn_footprint");

    for batch in [1usize, 64, 256, 1024] {
        group.throughput(criterion::Throughput::Elements(batch as u64));
        group.bench_function(format!("batch_{batch}"), |b| {
            b.iter_batched(
                VmIdentityDomain::new,
                |domain| {
                    let v: Vec<Process> = (0..batch)
                        .map(|i| make_process(&domain, black_box(i as u32)))
                        .collect();
                    black_box(v)
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

/// Measure the complete process-table admission path.
///
/// Unlike `spawn_footprint`, this includes PID generation, process
/// construction, and insertion into the local-pid map. The table is prepared
/// outside the timed region and dropped after it. This is the comparison row
/// for changes to table value ownership, such as storing a `Process` behind a
/// box: those changes do not appear in a `Process::new`-only benchmark.
fn bench_table_spawn(c: &mut Criterion) {
    let mut group = c.benchmark_group("process_table_spawn");

    for batch in [1usize, 64, 256, 1024] {
        group.throughput(criterion::Throughput::Elements(batch as u64));
        group.bench_function(format!("batch_{batch}"), |b| {
            b.iter_batched(
                || ProcessTable::new(Arc::new(AtomTable::default())),
                |mut table| {
                    for _ in 0..batch {
                        black_box(table.spawn(SpawnOpts::default()));
                    }
                    black_box(table)
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

/// Isolate the `SpawnDefaultsStore::get` read path -- the per-spawn cost that was
/// a `Mutex::lock` and is now a lock-free `ArcSwap` load. The throughput
/// element is one `get()`. A/B this against the prior Mutex form to see the
/// per-spawn lock-acquire cost the lever removed.
fn bench_spawn_defaults_get(c: &mut Criterion) {
    let mut group = c.benchmark_group("spawn_defaults_get");
    group.throughput(criterion::Throughput::Elements(1));
    let store = SpawnDefaultsStore::new();

    // One snapshot read per iteration. The returned SpawnDefaults is fed to
    // black_box so the load + clone are not optimised away; the caller does
    // not mutate it (this is the read-mostly spawn path).
    group.bench_function("read", |b| {
        b.iter(|| {
            let d = store.get();
            black_box(d.fullsweep_after);
            black_box(d.min_heap_size);
        });
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_spawn_footprint,
    bench_table_spawn,
    bench_spawn_defaults_get
);
criterion_main!(benches);
