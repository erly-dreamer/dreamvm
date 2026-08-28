//! Inbox selective-receive microbench: the BEAM `receive` scan cost.
//!
//! Re-establishes the selective-receive scan coverage that lived in the old
//! `dreamvm-mailbox` `benches/mailbox.rs` before the signal-message arrival-
//! ordering work moved the per-process queue into `dreamvm-process`'s unified
//! `Inbox` (and retired the standalone `Mailbox`). The scan -- and the
//! save-pointer behaviour it exercises -- now lives on `Inbox`, so the bench
//! lives here too.
//!
//! Three workloads (unchanged from the retired bench):
//!
//!   front_match  -- match at the head of a single-element queue (best case).
//!                   Measures base overhead: one predicate call + the
//!                   `VecDeque::remove(0)` excise.
//!   back_match   -- target at the tail, N non-matches before it (sizes 10,
//!                   100, 1000). Surfaces the O(n) `VecDeque::remove(i)` cost
//!                   flagged in `docs/crates/dreamvm-process.md`'s mid-queue
//!                   removal note; the 1000 case is the deep-queue baseline.
//!   interleaved  -- 10 selective receives over a mixed queue (5 non-matches
//!                   then a target, repeated). Exercises the save-pointer
//!                   optimisation: after each successful receive the pointer
//!                   resets to 0 and the next scan re-walks from the head.
//!
//! Run with `--features unsafe-arena` to measure the shipped (flip-ON) path.
//!
//! This benchmark is intentionally default-only. The selected mailbox owns
//! `ExecutionWord` roots and resolves them through the scheduler's exact
//! process term scope. It has no standalone `Term` predicate or `MsgToken`
//! envelope API, so compiling this legacy harness there would measure a
//! fabricated authority rather than the selected receive path.

#![allow(missing_docs)]

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::hint::black_box;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use criterion::{BatchSize, BenchmarkId, Criterion, criterion_group, criterion_main};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_mailbox::RecvResult;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::Inbox;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::MsgToken;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};

#[cfg(not(feature = "term-heap-kernel-migration"))]
const QUEUE_SIZES: &[usize] = &[10, 100, 1000];

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn int_term(n: i64) -> Term {
    Term::int(n)
}

/// `size - 1` non-matching messages followed by a sentinel (-1) at the tail.
/// The timed region performs the full scan to the tail.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_back_match(size: usize) -> Inbox {
    let mut inbox = Inbox::new();
    for i in 0..(size as i64 - 1) {
        inbox.push_message(int_term(i), MsgToken::Undefined);
    }
    inbox.push_message(int_term(-1), MsgToken::Undefined);
    inbox
}

/// A single matching message at the front.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_front_match() -> Inbox {
    let mut inbox = Inbox::new();
    inbox.push_message(int_term(1), MsgToken::Undefined);
    inbox
}

/// The interleaved workload: 5 non-matches then a sentinel, repeated 10 times.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn build_interleaved() -> Inbox {
    let mut inbox = Inbox::new();
    for round in 0..10_i64 {
        for j in 0..5_i64 {
            inbox.push_message(int_term(round * 100 + j), MsgToken::Undefined);
        }
        inbox.push_message(int_term(-(round + 1)), MsgToken::Undefined);
    }
    inbox
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_front_match(c: &mut Criterion) {
    let mut group = c.benchmark_group("inbox_recv");

    group.bench_function("front_match", |b| {
        b.iter_batched(
            build_front_match,
            |mut inbox| {
                let result = inbox.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == 1));
                let _ = black_box(result);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_back_match(c: &mut Criterion) {
    let mut group = c.benchmark_group("inbox_recv");

    for &size in QUEUE_SIZES {
        // SmallInput for the cheap size=10 setup; PerIteration for larger sizes
        // so per-iter construction is not amortised into the timed sample.
        let batch_size = if size <= 10 {
            BatchSize::SmallInput
        } else {
            BatchSize::PerIteration
        };

        group.bench_function(BenchmarkId::new("back_match", size), |b| {
            b.iter_batched(
                || build_back_match(size),
                |mut inbox| {
                    let result =
                        inbox.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n == -1));
                    let _ = black_box(result);
                },
                batch_size,
            );
        });
    }

    group.finish();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_interleaved(c: &mut Criterion) {
    let mut group = c.benchmark_group("inbox_recv");

    // Push 5 non-matching messages, then the target, 10 times; each receive
    // finds the target after scanning 5 non-matches. The save pointer resets
    // to 0 after each successful receive.
    group.bench_function("interleaved/10_receives_5_nonmatch", |b| {
        b.iter_batched(
            build_interleaved,
            |mut inbox| {
                let mut received = 0usize;
                for _ in 0..10 {
                    let result =
                        inbox.try_receive(|t| matches!(t.view(), ReprView::Int(n) if n < 0));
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

#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_group!(
    benches,
    bench_front_match,
    bench_back_match,
    bench_interleaved
);
#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_main!(benches);

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}
