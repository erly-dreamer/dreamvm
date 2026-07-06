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
//! Run with `--features unsafe-arena` to measure the shipped (flip-ON) path.

use std::hint::black_box;

use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
use dreamvm_process::{Process, SpawnOpts};
use dreamvm_term::Pid;
use erly_symbols::Pid as ErlPid;

fn make_process(seq: u32) -> Process {
    let node = "nonode@nohost".parse().expect("valid node atom");
    let pid = Pid::new(ErlPid::new(node, 1, seq, 0));
    Process::new(pid, SpawnOpts::default())
}

/// Allocate a batch of N fresh processes (drop happens implicitly via
/// `iter_batched`'s teardown of the returned Vec).
fn bench_spawn_footprint(c: &mut Criterion) {
    let mut group = c.benchmark_group("spawn_footprint");

    for batch in [1usize, 64, 256, 1024] {
        group.throughput(criterion::Throughput::Elements(batch as u64));
        group.bench_function(format!("batch_{batch}"), |b| {
            b.iter_batched(
                || (),
                |_| {
                    let v: Vec<Process> = (0..batch)
                        .map(|i| make_process(black_box(i as u32)))
                        .collect();
                    black_box(v)
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, bench_spawn_footprint);
criterion_main!(benches);
