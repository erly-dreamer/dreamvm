//! Actual `LiveSet::contains` under shared read pressure.
//!
//! The owning fixture publishes real standalone processes before measurement.
//! Dead queries name processes actually removed from that same table; foreign
//! queries name live processes in a second, independent VM. No replica set or
//! synthesized live PID participates. This is a process-component benchmark,
//! not a complete `is_process_alive/1` BIF or scheduler measurement.
//!
//! Criterion's iteration count is the exact aggregate probe count, even below
//! the reader count. The returned interval starts before releasing readers and
//! ends after joining them. Thread creation and fixture setup are outside it;
//! late worker startup, synchronization, query selection, result accounting and
//! joining remain inside. Report this whole interval per probe, not isolated
//! lookup latency. Readers share one actual LiveSet; they are not schedulers.

use std::hint::black_box;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use criterion::{Criterion, criterion_group, criterion_main};
use dreamvm_atom_table::AtomTable;
use dreamvm_process::{ProcessTable, SharedLiveSet, SpawnOpts};
use dreamvm_term::Pid;

type Query = (Pid, bool);

struct Fixture {
    table: ProcessTable,
    foreign_table: ProcessTable,
    live_set: SharedLiveSet,
    live: Vec<Query>,
    dead: Vec<Query>,
    foreign: Vec<Query>,
}

fn publish(table: &mut ProcessTable) -> Pid {
    let pid = table
        .reserve_direct_process(SpawnOpts::default())
        .expect("the standalone process reserves")
        .publish(table);
    assert!(table.contains(&pid));
    assert!(table.live_set_handle().contains(&pid));
    pid
}

impl Fixture {
    fn new(population: usize) -> Self {
        let mut table = ProcessTable::new(Arc::new(AtomTable::default()));
        let live_set = table.live_set_handle();
        let live: Vec<Query> = (0..population)
            .map(|_| (publish(&mut table), true))
            .collect();
        let dead = (0..population)
            .map(|_| {
                let pid = publish(&mut table);
                table.remove_process_halted(&pid);
                assert!(!table.contains(&pid));
                assert!(!live_set.contains(&pid));
                (pid, false)
            })
            .collect();
        // Independent VM ownership is intentional: no sibling constructor
        // attempts another term-domain claim in the original VM.
        let mut foreign_table = ProcessTable::new(Arc::new(AtomTable::default()));
        assert!(
            !table
                .identity_domain()
                .same_vm(foreign_table.identity_domain())
        );
        let foreign: Vec<Query> = (0..population)
            .map(|_| {
                let pid = publish(&mut foreign_table);
                assert!(!live_set.contains(&pid));
                (pid, false)
            })
            .collect();
        for ((local, _), (other, _)) in live.iter().zip(&foreign) {
            assert_eq!(
                (local.id(), local.serial()),
                (other.id(), other.serial()),
                "foreign controls deliberately collide with live numeric PID shells"
            );
        }
        Self {
            table,
            foreign_table,
            live_set,
            live,
            dead,
            foreign,
        }
    }

    fn validate(&self) {
        for (pid, expected) in self.live.iter().chain(&self.dead).chain(&self.foreign) {
            assert_eq!(self.live_set.contains(pid), *expected);
        }
        assert_eq!(self.table.len(), self.live.len());
        assert_eq!(self.foreign_table.len(), self.foreign.len());
    }
}

fn probe_count(total: u64, readers: usize, reader: usize) -> u64 {
    total / readers as u64 + u64::from((reader as u64) < total % readers as u64)
}

fn run_contention(
    live_set: &SharedLiveSet,
    queries: &Arc<Vec<Query>>,
    readers: usize,
    total_probes: u64,
) -> Duration {
    let start_flag = Arc::new(AtomicBool::new(false));
    let mut handles = Vec::with_capacity(readers);
    for reader in 0..readers {
        let count = probe_count(total_probes, readers, reader);
        let live_set = Arc::clone(live_set);
        let queries = Arc::clone(queries);
        let start_flag = Arc::clone(&start_flag);
        handles.push(thread::spawn(move || {
            while !start_flag.load(Ordering::Acquire) {
                std::hint::spin_loop();
            }
            let mut state = (reader as u64)
                .wrapping_mul(0x9E3779B97F4A7C15)
                .wrapping_add(1);
            let mut observed_hits = 0u64;
            let mut expected_hits = 0u64;
            for _ in 0..count {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                let (pid, expected) = &queries[(state as usize) % queries.len()];
                observed_hits += u64::from(live_set.contains(black_box(pid)));
                expected_hits += u64::from(*expected);
            }
            assert_eq!(observed_hits, expected_hits, "actual liveness results");
            black_box(observed_hits);
            count
        }));
    }
    let start = Instant::now();
    start_flag.store(true, Ordering::Release);
    let mut completed = 0;
    for handle in handles {
        completed += handle.join().expect("reader panicked");
    }
    assert_eq!(completed, total_probes, "Criterion denominator is exact");
    start.elapsed()
}

fn live_set_contains(c: &mut Criterion) {
    let fixture = Fixture::new(4096);
    fixture.validate();
    let mut mixed = Vec::with_capacity(fixture.live.len() * 3);
    for index in 0..fixture.live.len() {
        mixed.push(fixture.live[index].clone());
        mixed.push(fixture.dead[index].clone());
        mixed.push(fixture.foreign[index].clone());
    }
    let queries = [
        ("live", Arc::new(fixture.live.clone())),
        ("dead", Arc::new(fixture.dead.clone())),
        ("foreign", Arc::new(fixture.foreign.clone())),
        ("mixed", Arc::new(mixed)),
    ];
    let mut group = c.benchmark_group("live_set_contains");
    for readers in [1usize, 4, 8, 16] {
        // Include Criterion's small calibration counts in the denominator
        // law; readers with zero assigned work must perform zero lookups.
        for total in [0, 1, 3, 7, 16, 17, 33] {
            assert_eq!(
                (0..readers)
                    .map(|reader| probe_count(total, readers, reader))
                    .sum::<u64>(),
                total
            );
        }
        for (name, queries) in &queries {
            group.bench_function(format!("production_{name}_readers_{readers}"), |b| {
                b.iter_custom(|iters| run_contention(&fixture.live_set, queries, readers, iters));
            });
        }
    }
    group.finish();
    fixture.validate();
}

criterion_group!(benches, live_set_contains);
criterion_main!(benches);
