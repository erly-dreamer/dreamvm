//! Send-envelope microbench: the non-copy half of messaging.
//!
//! Messaging cost has two halves: (1) the term COPY (optimized separately) and
//! (2) the ENVELOPE -- the allocation/wrapping/enqueue work around each send:
//! building the mailbox node, the parallel seq_trace token slot, the enqueue
//! bookkeeping. This bench isolates (2): it pushes an ALREADY-immediate term
//! (an integer -- never heap-allocated, so `copy_into` is a no-op-shaped word
//! copy) so the measurement reflects the envelope, not the copy.
//!
//! The fan-out shape (one term, N enqueues to N mailboxes) is the workload the
//! Phoenix PubSub measurement found failing: a single publish pays the envelope
//! cost once per subscriber.
//!
//! Run with `--features unsafe-arena` to measure the shipped (flip-ON) path.
//!
//! This benchmark is intentionally default-only. Its measured envelope is the
//! retired `Term` plus optional `MsgToken` mailbox node. The selected path
//! publishes `ExecutionWord` roots through a scheduler-owned heap transaction
//! and has no equivalent standalone `Process::push_with_token` operation.

#[cfg(not(feature = "term-heap-kernel-migration"))]
use std::hint::black_box;

#[cfg(not(feature = "term-heap-kernel-migration"))]
use criterion::{BatchSize, Criterion, criterion_group, criterion_main};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{Process, SpawnOpts};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{Term, VmIdentityDomain};

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn make_process(domain: &VmIdentityDomain, seq: u32) -> Process {
    let pid = domain
        .mint_pid(seq + 1, 0)
        .expect("benchmark pid stays in range");
    Process::new(domain.clone(), pid, SpawnOpts::default())
}

/// Fan-out: one publish term, N receiver mailboxes, push the term to each.
/// Mirrors `pg:get_members` -> N `!` deliveries off a single broadcast.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fanout_push(procs: &mut [Process], term: &Term) {
    for p in procs.iter_mut() {
        p.push_with_token(term.clone(), None);
    }
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn bench_envelope(c: &mut Criterion) {
    let mut group = c.benchmark_group("send_envelope");

    // The published payload: an immediate integer. `copy_into` on an immediate
    // is a word copy, so the envelope (mailbox node + token slot + enqueue)
    // dominates the measurement.
    let payload = Term::int(42);

    for fanout in [1usize, 8, 64, 256] {
        group.throughput(criterion::Throughput::Elements(fanout as u64));
        group.bench_function(format!("fanout_{fanout}"), |b| {
            b.iter_batched(
                || {
                    let domain = VmIdentityDomain::new();
                    (0..fanout)
                        .map(|i| make_process(&domain, i as u32))
                        .collect::<Vec<_>>()
                },
                |mut procs| {
                    fanout_push(black_box(&mut procs), black_box(&payload));
                    procs
                },
                BatchSize::SmallInput,
            );
        });
    }

    group.finish();
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_group!(benches, bench_envelope);
#[cfg(not(feature = "term-heap-kernel-migration"))]
criterion_main!(benches);

#[cfg(feature = "term-heap-kernel-migration")]
fn main() {}
