//! Point-read contention benchmark for the per-VM persistent-term table.
//!
//! Every DREAM scheduler reads the same VM table. This benchmark keeps worker
//! threads alive across Criterion iterations and performs only immediate-term
//! hits, isolating table lookup and read-lock coordination from term-copy
//! allocation.
//!
//! The lasting A/B has two arms:
//!
//! - `legacy` mirrors the former single `RwLock<HashMap<Term, Term>>`.
//! - `table` drives the real [`PersistentTermTable`] implementation.
//!
//! Each worker cycles through a distinct part of a prefilled key set. The timed
//! duration covers `READS_PER_WORKER * readers` successful reads. A scalable
//! table keeps duration near-flat as readers rise because the aggregate work
//! rises with the available parallelism. Rising duration identifies shared
//! read-side coordination.

use std::collections::HashMap;
use std::hint::black_box;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, RwLock};
use std::thread::{self, JoinHandle};

use criterion::{BenchmarkId, Criterion, criterion_group, criterion_main};
use dreamvm_persistent_term::PersistentTermTable;
use dreamvm_term::{Arena, OffHeapTerm, Term};

const KEY_COUNT: usize = 4_096;
const READS_PER_WORKER: usize = 8_192;

trait PointTable: Send + Sync + 'static {
    fn get(&self, key: &Term) -> Option<Term>;
}

struct LegacyTable(RwLock<HashMap<OffHeapTerm, OffHeapTerm>>);

impl PointTable for LegacyTable {
    fn get(&self, key: &Term) -> Option<Term> {
        let mut arena = Arena::current();
        self.0
            .read()
            .expect("legacy persistent-term table poisoned")
            .get(key)
            .map(|value| value.copy_into(&mut arena))
    }
}

impl PointTable for PersistentTermTable {
    fn get(&self, key: &Term) -> Option<Term> {
        PersistentTermTable::get(self, key)
    }
}

struct WorkerPool {
    threads: Vec<JoinHandle<()>>,
    start: Arc<Barrier>,
    end: Arc<Barrier>,
    shutdown: Arc<AtomicBool>,
}

impl WorkerPool {
    fn new(table: Arc<dyn PointTable>, readers: usize) -> Self {
        let start = Arc::new(Barrier::new(readers + 1));
        let end = Arc::new(Barrier::new(readers + 1));
        let shutdown = Arc::new(AtomicBool::new(false));
        let mut threads = Vec::with_capacity(readers);

        for worker in 0..readers {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let end = Arc::clone(&end);
            let shutdown = Arc::clone(&shutdown);
            threads.push(thread::spawn(move || {
                loop {
                    start.wait();
                    if shutdown.load(Ordering::Acquire) {
                        break;
                    }

                    let mut hits = 0usize;
                    let offset = worker.wrapping_mul(997);
                    for read in 0..READS_PER_WORKER {
                        let key = Term::int(((offset + read) % KEY_COUNT) as i64);
                        hits += table.get(&key).is_some() as usize;
                    }
                    black_box(hits);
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
            thread.join().expect("persistent-term reader panicked");
        }
    }
}

fn legacy_table() -> Arc<dyn PointTable> {
    let entries = (0..KEY_COUNT)
        .map(|key| {
            (
                OffHeapTerm::detach(&Term::int(key as i64)),
                OffHeapTerm::detach(&Term::int((key * 3) as i64)),
            )
        })
        .collect();
    Arc::new(LegacyTable(RwLock::new(entries)))
}

fn real_table() -> Arc<dyn PointTable> {
    let table = PersistentTermTable::new();
    for key in 0..KEY_COUNT {
        table.put(Term::int(key as i64), Term::int((key * 3) as i64));
    }
    Arc::new(table)
}

fn read_contention(c: &mut Criterion) {
    let mut group = c.benchmark_group("persistent_term_read_contention");
    for readers in [1usize, 2, 4, 8, 16] {
        for (name, table) in [("legacy", legacy_table()), ("table", real_table())] {
            let pool = WorkerPool::new(table, readers);
            group.bench_with_input(BenchmarkId::new(name, readers), &readers, |bencher, _| {
                bencher.iter(|| pool.run())
            });
        }
    }
    group.finish();
}

criterion_group!(benches, read_contention);
criterion_main!(benches);
