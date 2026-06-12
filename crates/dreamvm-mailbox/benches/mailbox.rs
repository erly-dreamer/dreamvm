// Criterion benchmarks for dreamvm-mailbox selective-receive scan.
//
// Three workloads:
//
//   front_match  -- match at the head of the queue (best case).
//                   Single message; matcher always succeeds.
//                   Measures base overhead: one predicate call + VecDeque::remove(0).
//
//   back_match   -- target message at the tail; N non-matches precede it.
//                   Three queue sizes: 10, 100, 1000.
//                   Surfaces the O(n) VecDeque::remove(i) cost flagged in the A4
//                   scope doc. The 1000-message case is the worst-case baseline
//                   for selective receive on a deep queue.
//
//   interleaved  -- 10 selective receives interleaved with pushes.
//                   Models the realistic "process polling a mixed-type queue"
//                   pattern; exercises the save-pointer optimisation.
//
// Performance budget (from `docs/crates/dreamvm-mailbox.md`):
//   front_match: O(100 ns).
//   back_match/10: O(1 us).
//   back_match/1000: baseline; candidate for unsafe-arena or indexed deque
//                    optimisation per ADR 0009 if this exceeds 1 ms.

#![allow(missing_docs)]

use std::hint::black_box;

use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_mailbox::{Mailbox, RecvResult};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Bench constants
// ---------------------------------------------------------------------------

const QUEUE_SIZES: &[usize] = &[10, 100, 1000];

// ---------------------------------------------------------------------------
// Term builder helpers
// ---------------------------------------------------------------------------

fn int_term(n: i64) -> Term {
    Term::int(n)
}

// ---------------------------------------------------------------------------
// Setup helpers (outside the timed region)
// ---------------------------------------------------------------------------

/// Build a mailbox with `size - 1` non-matching messages followed by a
/// sentinel (-1) at the tail. The timed region only performs the scan.
fn build_mailbox_back_match(size: usize) -> Mailbox {
    let mut mb = Mailbox::new();
    for i in 0..(size as i64 - 1) {
        mb.push(int_term(i));
    }
    mb.push(int_term(-1));
    mb
}

/// Build a mailbox with a single matching message at the front.
fn build_mailbox_front_match() -> Mailbox {
    let mut mb = Mailbox::new();
    mb.push(int_term(1));
    mb
}

/// Build a mailbox for the interleaved workload: 5 non-matches then a
/// sentinel, repeated 10 times.
fn build_mailbox_interleaved() -> Mailbox {
    let mut mb = Mailbox::new();
    for round in 0..10_i64 {
        for j in 0..5_i64 {
            mb.push(int_term(round * 100 + j));
        }
        mb.push(int_term(-(round + 1)));
    }
    mb
}

// ---------------------------------------------------------------------------
// Benchmark: front_match -- match at the head of a single-element queue
// ---------------------------------------------------------------------------

fn bench_front_match(c: &mut Criterion) {
    let mut group = c.benchmark_group("mailbox");

    group.bench_function("front_match", |b| {
        b.iter_batched(
            build_mailbox_front_match,
            |mut mb| {
                let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 1));
                black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: back_match -- scan through N non-matches to reach the target
// ---------------------------------------------------------------------------

fn bench_back_match(c: &mut Criterion) {
    let mut group = c.benchmark_group("mailbox");

    for &size in QUEUE_SIZES {
        // SmallInput for size=10 (cheap setup); PerIteration for larger sizes
        // where accounting per-iter avoids amortising construction into the sample.
        let batch_size = if size <= 10 {
            BatchSize::SmallInput
        } else {
            BatchSize::PerIteration
        };

        group.bench_function(BenchmarkId::new("back_match", size), |b| {
            b.iter_batched(
                || build_mailbox_back_match(size),
                |mut mb| {
                    let result =
                        mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == -1));
                    black_box(result);
                },
                batch_size,
            );
        });
    }

    group.finish();
}

// ---------------------------------------------------------------------------
// Benchmark: interleaved -- 10 receives with pushes between each
// ---------------------------------------------------------------------------

fn bench_interleaved(c: &mut Criterion) {
    let mut group = c.benchmark_group("mailbox");

    // Pattern: push 5 non-matching messages, then the target, 10 times.
    // Each receive finds the target after scanning 5 non-matches.
    // The save-pointer is reset to 0 after each successful receive.
    group.bench_function("interleaved/10_receives_5_nonmatch", |b| {
        b.iter_batched(
            build_mailbox_interleaved,
            |mut mb| {
                let mut received = 0usize;
                for _ in 0..10 {
                    let result = mb.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n < 0));
                    if matches!(result, RecvResult::Consumed(_)) {
                        received += 1;
                    }
                }
                black_box(received);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

criterion_group!(
    benches,
    bench_front_match,
    bench_back_match,
    bench_interleaved
);
criterion_main!(benches);
