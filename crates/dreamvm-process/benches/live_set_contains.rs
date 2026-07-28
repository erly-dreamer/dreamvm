//! Live-set read-path contention bench: the per-`is_process_alive` cost of the
//! node-global live-pid set under multi-scheduler read pressure.
//!
//! `erlang:is_process_alive/1` reads the node-global live set once per probe
//! when the target pid is homed on a sibling scheduler (the logger / sys /
//! monitor-setup hot path: OTP's `logger_h_common:log/2` asserts
//! `true = is_process_alive(OlpPid)` on EVERY log event). The set is read-heavy
//! and written at spawn / exit, so the read path's per-probe cost under
//! concurrent readers is the lever.
//!
//! This bench drives `contains` from N threads against a pre-populated set,
//! measuring the per-probe wall-clock cost as N grows. Two arms are kept
//! inline as a lasting A/B reference:
//!
//! - `legacy_threads_N` -- a single global `RwLock<HashSet<DreamPid>>`, the
//!   pre-lever shape. Every reader takes the SAME lock, so the read-side
//!   atomic lives on ONE cache line bounced across all N readers; per-probe
//!   cost climbs as N rises.
//! - `sharded_threads_N` -- sixteen independent `RwLock<HashSet<DreamPid>>`
//!   buckets keyed by `pid.id() & 15`, the landed shape. A probe locks ONE
//!   shard, so concurrent probes for different pids take different locks and
//!   do not bounce one another's cache lines.
//!
//! Both arms are self-contained (they mirror the data-structure shapes, not
//! the call sites), so the measurement isolates the set's read-path cost from
//! any per-call-site overhead. The relative curve is sound on powersave; the
//! per-probe cost at fixed N is the directional signal for the lever.
//!
//! Run with `--features unsafe-arena` to match the shipped build.

use std::collections::HashSet;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_term::{Pid as DreamPid, VmIdentityDomain};

/// Shard count for the sharded arm. Matches the landed `LiveSet`.
const NUM_SHARDS: usize = 16;
const SHARD_MASK: usize = NUM_SHARDS - 1;

/// The pre-lever shape: one node-global `RwLock<HashSet<DreamPid>>`. Every
/// reader takes this lock.
struct LegacyLiveSet(RwLock<HashSet<DreamPid>>);

impl LegacyLiveSet {
    fn contains(&self, pid: &DreamPid) -> bool {
        self.0.read().expect("poisoned").contains(pid)
    }
}

/// The landed shape: `NUM_SHARDS` independent shard locks. A probe locks one.
struct ShardedLiveSet {
    shards: [RwLock<HashSet<DreamPid>>; NUM_SHARDS],
}

impl ShardedLiveSet {
    fn from_pids<I: IntoIterator<Item = DreamPid>>(pids: I) -> Self {
        let mut shards: [RwLock<HashSet<DreamPid>>; NUM_SHARDS] =
            core::array::from_fn(|_| RwLock::new(HashSet::new()));
        for pid in pids {
            let idx = (pid.id() as usize) & SHARD_MASK;
            shards[idx]
                .get_mut()
                .expect("owned during build")
                .insert(pid);
        }
        ShardedLiveSet { shards }
    }

    fn contains(&self, pid: &DreamPid) -> bool {
        let idx = (pid.id() as usize) & SHARD_MASK;
        self.shards[idx].read().expect("poisoned").contains(pid)
    }
}

/// Build `n` synthetic local pids with round-robin ids (matching the live
/// `PidGenerator`, which increments `id` by one per spawn).
fn bench_pids(n: u32) -> Vec<DreamPid> {
    let domain = VmIdentityDomain::new();
    (1..=n)
        .map(|i| domain.mint_pid(i, 0).expect("valid benchmark pid"))
        .collect()
}

/// Drive `set.contains` from `n_threads` threads, each probing `total_probes /
/// n_threads` pids drawn from a per-thread pseudo-random walk over the full pid
/// range. Returns the wall-clock duration from the release instant to join.
///
/// The random walk is the realistic cross-scheduler probe mix: any scheduler
/// may probe any pid, so two threads collide on a shard only when they happen
/// to probe pids in the same shard at the same instant. The legacy arm bounces
/// its one global lock on every probe regardless; the sharded arm spreads
/// probes across `NUM_SHARDS` independent locks.
fn run_contention<S: Send + Sync + 'static>(
    set: &Arc<S>,
    contains_fn: fn(&S, &DreamPid) -> bool,
    pids: &[DreamPid],
    n_threads: usize,
    total_probes: u64,
) -> Duration {
    let per_thread = (total_probes / n_threads.max(1) as u64).max(1);
    let start_flag = Arc::new(AtomicBool::new(false));
    let n_pids = pids.len();
    let mut handles = Vec::with_capacity(n_threads);
    for tid in 0..n_threads {
        let set = Arc::clone(set);
        let start_flag = Arc::clone(&start_flag);
        let pids = pids.to_vec();
        handles.push(thread::spawn(move || {
            while !start_flag.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            // Per-thread xorshift64 walk over the pid range (distinct seed per
            // thread -> distinct probe sequences; collisions are incidental and
            // match the realistic any-pid-probe mix).
            let mut state = (tid as u64)
                .wrapping_mul(0x9E3779B97F4A7C15)
                .wrapping_add(1);
            let mut acc = 0u64;
            for _ in 0..per_thread {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let idx = (state as usize) % n_pids;
                acc += contains_fn(&set, &pids[idx]) as u64;
            }
            black_box(acc);
        }));
    }
    let start = Instant::now();
    start_flag.store(true, Ordering::Release);
    for h in handles {
        h.join().expect("worker panicked");
    }
    start.elapsed()
}

/// `iter_custom` wrapper: criterion picks `iters` (total probes across all
/// threads); the reported time is wall-clock / iters = per-probe cost.
fn bench_contains<S: Send + Sync + 'static>(
    b: &mut criterion::Bencher,
    set: Arc<S>,
    contains_fn: fn(&S, &DreamPid) -> bool,
    pids: Arc<Vec<DreamPid>>,
    n_threads: usize,
) {
    b.iter_custom(|iters| run_contention(&set, contains_fn, &pids, n_threads, iters));
}

fn live_set_contains(c: &mut Criterion) {
    let mut group = c.benchmark_group("live_set_contains");
    let pids = Arc::new(bench_pids(4096));
    let thread_counts = [1usize, 4, 8, 16];

    for &n_threads in &thread_counts {
        let legacy = Arc::new(LegacyLiveSet(RwLock::new(pids.iter().cloned().collect())));
        group.bench_function(format!("legacy_threads_{n_threads}"), |b| {
            bench_contains(
                b,
                Arc::clone(&legacy),
                LegacyLiveSet::contains,
                Arc::clone(&pids),
                n_threads,
            );
        });

        let sharded = Arc::new(ShardedLiveSet::from_pids(pids.iter().cloned()));
        group.bench_function(format!("sharded_threads_{n_threads}"), |b| {
            bench_contains(
                b,
                Arc::clone(&sharded),
                ShardedLiveSet::contains,
                Arc::clone(&pids),
                n_threads,
            );
        });
    }

    group.finish();
}

criterion_group!(benches, live_set_contains);
criterion_main!(benches);
