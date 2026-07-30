//! Cons-slab owner-registry contention benchmark.
//!
//! A cross-thread cons free must map one slot address back to its owning slab.
//! This benchmark isolates that lookup over a realistic multi-scheduler set of
//! retained slab ranges. It keeps workers alive across Criterion iterations so
//! the timed region contains only successful registry reads.
//!
//! The lasting A/B has two self-contained arms:
//!
//! - `legacy` mirrors the former process-global `RwLock<Vec<Range>>` and
//!   linear scan.
//! - `snapshot` mirrors the landed immutable `ArcSwap<Vec<Range>>` and binary
//!   search.
//!
//! Registration and reclamation are deliberately outside the benchmark. Slab
//! creation amortizes one publication over 4,096 cons allocations, while an
//! ownership lookup occurs for each remote free.

use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, RwLock};
use std::thread::{self, JoinHandle};

use arc_swap::ArcSwap;
use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};

const RANGE_COUNT: usize = 64;
const RANGE_BYTES: usize = 64 * 1024;
const LOOKUPS_PER_WORKER: usize = 16_384;

#[derive(Clone, Copy)]
struct Range {
    start: usize,
    end: usize,
    owner: usize,
}

trait OwnerRegistry: Send + Sync + 'static {
    fn owner_of(&self, address: usize) -> Option<usize>;
}

struct LegacyRegistry(RwLock<Vec<Range>>);

impl OwnerRegistry for LegacyRegistry {
    fn owner_of(&self, address: usize) -> Option<usize> {
        self.0
            .read()
            .expect("legacy registry poisoned")
            .iter()
            .find(|range| address >= range.start && address < range.end)
            .map(|range| range.owner)
    }
}

struct SnapshotRegistry(ArcSwap<Vec<Range>>);

impl OwnerRegistry for SnapshotRegistry {
    fn owner_of(&self, address: usize) -> Option<usize> {
        let ranges = self.0.load();
        let candidate = ranges
            .partition_point(|range| range.start <= address)
            .checked_sub(1)?;
        let range = ranges[candidate];
        (address < range.end).then_some(range.owner)
    }
}

struct WorkerPool {
    threads: Vec<JoinHandle<()>>,
    start: Arc<Barrier>,
    end: Arc<Barrier>,
    shutdown: Arc<AtomicBool>,
}

impl WorkerPool {
    fn new(registry: Arc<dyn OwnerRegistry>, readers: usize) -> Self {
        let start = Arc::new(Barrier::new(readers + 1));
        let end = Arc::new(Barrier::new(readers + 1));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::with_capacity(readers);

        for worker in 0..readers {
            let registry = Arc::clone(&registry);
            let start = Arc::clone(&start);
            let end = Arc::clone(&end);
            let shutdown = Arc::clone(&shutdown);
            threads.push(thread::spawn(move || {
                loop {
                    start.wait();
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }

                    let mut state = (worker as u64 + 1).wrapping_mul(0x9E37_79B9);
                    let mut owners = 0usize;
                    for _ in 0..LOOKUPS_PER_WORKER {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        let range = state as usize % RANGE_COUNT;
                        let offset = (state.rotate_left(19) as usize) % RANGE_BYTES;
                        let address = range * RANGE_BYTES + offset;
                        owners = owners
                            .wrapping_add(registry.owner_of(address).expect("prefilled owner"));
                    }
                    black_box(owners);
                    end.wait();
                }
            }));
        }

        Self {
            threads,
            start,
            end,
            shutdown,
        }
    }

    fn run(&self) {
        self.start.wait();
        self.end.wait();
    }
}

impl Drop for WorkerPool {
    fn drop(&mut self) {
        self.shutdown.store(true, Ordering::Release);
        self.start.wait();
        for thread in self.threads.drain(..) {
            thread.join().expect("registry reader panicked");
        }
    }
}

fn ranges() -> Vec<Range> {
    (0..RANGE_COUNT)
        .map(|owner| Range {
            start: owner * RANGE_BYTES,
            end: (owner + 1) * RANGE_BYTES,
            owner,
        })
        .collect()
}

fn legacy_registry() -> Arc<dyn OwnerRegistry> {
    Arc::new(LegacyRegistry(RwLock::new(ranges())))
}

fn snapshot_registry() -> Arc<dyn OwnerRegistry> {
    Arc::new(SnapshotRegistry(ArcSwap::from_pointee(ranges())))
}

fn cons_registry(c: &mut Criterion) {
    let mut group = c.benchmark_group("cons_registry_owner_lookup");
    for readers in [1usize, 2, 4, 8, 16] {
        for (name, registry) in [
            ("legacy", legacy_registry()),
            ("snapshot", snapshot_registry()),
        ] {
            let pool = WorkerPool::new(registry, readers);
            group.bench_with_input(BenchmarkId::new(name, readers), &readers, |bencher, _| {
                bencher.iter(|| pool.run())
            });
        }
    }
    group.finish();
}

criterion_group!(benches, cons_registry);
criterion_main!(benches);
