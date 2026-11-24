//! Measures the cost of handing blocking file work to a worker.
//!
//! Self-relative guidance numbers, NOT a pass/fail gate. Three questions a
//! dirty-BIF author needs answered:
//!
//! 1. **Checkpoint overhead** -- what does one `CancelToken::is_cancelled()`
//!    poll cost? This sets how often a dirty closure can afford to check for
//!    cancellation. If a poll is ~1ns, checking every few thousand iterations of
//!    real work is free.
//!
//! 2. **Offload round trip** -- the fixed cost of handing a closure to the
//!    blocking pool and awaiting it (`spawn_blocking(..).await`). This is the
//!    floor the dirty path pays even for trivial work.
//!
//! 3. **Offload crossover** -- how big must the work be before running it on the
//!    blocking pool (off the scheduler thread) beats running it inline? Below
//!    the crossover the round-trip dominates; above it, keeping the scheduler
//!    thread free wins. Measured here as inline compute at a few work sizes so
//!    the crossover can be read against the round-trip floor.
//!
//! These compare the Tokio-backed trap arm with direct synchronous work using
//! the public `CancelToken` + `tokio::task::spawn_blocking`; the crate-internal
//! wrapper adds only a token clone and a `CancelOnDrop`, both negligible against
//! the spawn_blocking handoff. Scheduler-safety tests cover the no-runtime
//! standard-thread fallback; this benchmark measures only the Tokio-backed
//! implementation.

use std::hint::black_box;
use std::sync::Arc;
use std::time::Duration;

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_resources::cancel::CancelToken;

/// A unit of representative dirty-CPU work: sum a slice, polling for
/// cancellation once per `mask + 1` iterations. `mask` must be `2^k - 1` so the
/// cadence gate is a cheap `&` rather than a per-iteration division -- a naive
/// `i % n` with a runtime divisor costs ~1ns/iteration and swamps the ~0.4ns
/// poll it guards (a guidance point in itself: gate checkpoints with a
/// power-of-two mask, not modulo). `mask == 0` polls every iteration; a mask of
/// `usize::MAX` polls only at `i == 0` -- the no-checkpoint baseline.
fn work_with_checkpoints(data: &[u64], token: &CancelToken, mask: usize) -> u64 {
    let mut acc = 0u64;
    for (i, &v) in data.iter().enumerate() {
        if i & mask == 0 && token.is_cancelled() {
            return acc;
        }
        acc = acc.wrapping_add(v.wrapping_mul(31));
    }
    acc
}

fn bench_checkpoint_overhead(c: &mut Criterion) {
    let token = CancelToken::new();
    let mut group = c.benchmark_group("dirty_checkpoint");
    // Cost of a single poll, isolated.
    group.bench_function("is_cancelled_poll", |b| {
        b.iter(|| black_box(black_box(&token).is_cancelled()));
    });
    // Same fixed work, checkpointing at different cadences -- shows the poll's
    // marginal cost against real work (`never` is the no-checkpoint baseline;
    // `every_1` the worst case of polling on every iteration).
    let data: Vec<u64> = (0..4096).collect();
    // (label, mask): poll every iteration, every 16, every 256, and never.
    for (label, mask) in [
        ("every_1", 0usize),
        ("every_16", 15),
        ("every_256", 255),
        ("never", usize::MAX),
    ] {
        group.bench_with_input(BenchmarkId::new("work_4096", label), &mask, |b, &m| {
            b.iter(|| black_box(work_with_checkpoints(black_box(&data), &token, m)))
        });
    }
    group.finish();
}

fn bench_offload_roundtrip(c: &mut Criterion) {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .build()
        .expect("bench runtime");

    let mut group = c.benchmark_group("dirty_offload");

    // The fixed round-trip floor: offload a trivial closure and await it.
    group.bench_function("roundtrip_trivial", |b| {
        b.iter(|| {
            rt.block_on(async {
                let token = CancelToken::new();
                let closure_token = token.clone();
                let jh = tokio::task::spawn_blocking(move || {
                    black_box(closure_token.is_cancelled());
                    0u64
                });
                black_box(jh.await.expect("join"))
            })
        });
    });

    // Crossover: inline vs offloaded compute at rising work sizes. Read the size
    // at which offloaded wall-time stops being dominated by the round-trip floor
    // against the inline curve.
    for size in [64usize, 1024, 16_384, 262_144] {
        let raw: Vec<u64> = (0..size as u64).collect();
        let data: Arc<[u64]> = Arc::from(raw.clone().into_boxed_slice());

        group.bench_with_input(BenchmarkId::new("inline", size), &data, |b, data| {
            let token = CancelToken::never();
            b.iter(|| black_box(work_with_checkpoints(black_box(data), &token, 255)));
        });

        group.bench_with_input(BenchmarkId::new("offloaded", size), &data, |b, data| {
            b.iter(|| {
                rt.block_on(async {
                    let data = Arc::clone(data);
                    let token = CancelToken::new();
                    let closure_token = token.clone();
                    let jh = tokio::task::spawn_blocking(move || {
                        work_with_checkpoints(&data, &closure_token, 255)
                    });
                    black_box(jh.await.expect("join"))
                })
            });
        });

        group.bench_with_input(
            BenchmarkId::new("offloaded_clone", size),
            &raw,
            |b, data| {
                b.iter(|| {
                    rt.block_on(async {
                        let data = data.clone();
                        let token = CancelToken::new();
                        let closure_token = token.clone();
                        let jh = tokio::task::spawn_blocking(move || {
                            work_with_checkpoints(&data, &closure_token, 255)
                        });
                        black_box(jh.await.expect("join"))
                    })
                });
            },
        );
    }

    group.finish();
}

criterion_group! {
    name = benches;
    config = Criterion::default().measurement_time(Duration::from_secs(3));
    targets = bench_checkpoint_overhead, bench_offload_roundtrip
}
criterion_main!(benches);
