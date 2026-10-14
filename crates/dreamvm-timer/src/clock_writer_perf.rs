//! Fixed reader work concurrent with admitted native clock finalizations.
use super::*;
use std::hint::black_box;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier};
use std::time::Instant;

#[test]
#[ignore = "fixed-work release clock reader/writer qualification"]
fn native_writer_fixed_work() {
    let iterations: u64 = std::env::var("DREAM_CLOCK_ITERS").unwrap().parse().unwrap();
    let updates: usize = std::env::var("DREAM_CLOCK_UPDATES")
        .unwrap()
        .parse()
        .unwrap();
    let readers: usize = std::env::var("DREAM_CLOCK_READERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0 && updates > 0 && matches!(readers, 1 | 4));
    let policy = std::env::var("DREAM_CLOCK_MODE").unwrap();
    let mode = match policy.as_str() {
        "no" => TimeWarpMode::No,
        "single" | "single-final" => TimeWarpMode::Single,
        "multi" => TimeWarpMode::Multi,
        _ => panic!("unknown clock policy"),
    };
    let cpus: Option<Vec<usize>> = std::env::var("DREAM_CLOCK_CPUS")
        .ok()
        .map(|value| value.split(',').map(|cpu| cpu.parse().unwrap()).collect());
    if let Some(cpus) = &cpus {
        assert_eq!(cpus.len(), readers + 1);
        assert!(
            cpus.iter()
                .enumerate()
                .all(|(index, cpu)| !cpus[..index].contains(cpu))
        );
        #[cfg(not(target_os = "linux"))]
        panic!("worker affinity currently qualifies Linux only");
    }
    let clock = Arc::new(VmClock::new(mode).unwrap());
    if policy == "single-final" {
        clock
            .admit(clock.prepare_finalize().unwrap())
            .unwrap()
            .commit();
    }
    let barrier = Arc::new(Barrier::new(readers + 1));
    let active = AtomicUsize::new(readers);
    std::thread::scope(|scope| {
        let mut threads = Vec::with_capacity(readers);
        for index in 0..readers {
            let clock = Arc::clone(&clock);
            let barrier = Arc::clone(&barrier);
            let cpus = &cpus;
            let active = &active;
            threads.push(scope.spawn(move || {
                bind_worker(cpus.as_deref(), index);
                let mut previous = i64::MIN;
                barrier.wait();
                for _ in 0..iterations {
                    let observed = clock.observe().unwrap();
                    assert!(observed.monotonic_ns >= previous);
                    assert_eq!(
                        observed.system_ns,
                        observed
                            .monotonic_ns
                            .checked_add(observed.offset_ns)
                            .unwrap()
                    );
                    previous = observed.monotonic_ns;
                    black_box(observed);
                    black_box(clock.time_until_update().unwrap());
                    // Readers can prepare due proposals while the writer is
                    // active; only this original writer publishes any state.
                    black_box(clock.prepare_update().unwrap());
                }
                active.fetch_sub(1, Ordering::SeqCst);
                iterations
            }));
        }
        let writer_clock = Arc::clone(&clock);
        let writer_barrier = Arc::clone(&barrier);
        let writer_cpus = &cpus;
        let writer_active = &active;
        let writer = scope.spawn(move || {
            bind_worker(writer_cpus.as_deref(), readers);
            let mut latencies = Vec::with_capacity(updates);
            let mut concurrent_latencies = Vec::with_capacity(updates);
            writer_barrier.wait();
            for index in 0..updates {
                let all_readers_active = writer_active.load(Ordering::SeqCst) == readers;
                let started = Instant::now();
                let update = writer_clock.prepare_finalize().unwrap();
                let expected = match mode {
                    TimeWarpMode::No => TimeOffsetState::Final,
                    TimeWarpMode::Multi => TimeOffsetState::Volatile,
                    TimeWarpMode::Single if index == 0 && policy == "single" => {
                        TimeOffsetState::Preliminary
                    }
                    TimeWarpMode::Single => TimeOffsetState::Final,
                };
                assert_eq!(update.prior_offset_state(), Some(expected));
                assert_eq!(
                    update.offset_change().is_some(),
                    expected == TimeOffsetState::Preliminary
                );
                writer_clock.admit(update).unwrap().commit();
                let elapsed = started.elapsed().as_nanos();
                latencies.push(elapsed);
                if all_readers_active && writer_active.load(Ordering::SeqCst) == readers {
                    concurrent_latencies.push(elapsed);
                }
            }
            latencies.sort_unstable();
            println!(
                "writer_updates={updates} writer_p50_ns={} writer_p95_ns={} writer_max_ns={}",
                latencies[updates / 2],
                latencies[(updates - 1) * 95 / 100],
                latencies[updates - 1]
            );
            concurrent_latencies.sort_unstable();
            let count = concurrent_latencies.len();
            if count > 0 {
                println!(
                    "all_readers_active_updates={count} concurrent_writer_p50_ns={} concurrent_writer_p95_ns={} concurrent_writer_max_ns={}",
                    concurrent_latencies[count / 2],
                    concurrent_latencies[(count - 1) * 95 / 100],
                    concurrent_latencies[count - 1]
                );
            } else {
                println!("all_readers_active_updates=0");
            }
            updates as u64
        });
        let completed: u64 = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();
        let published = writer.join().unwrap();
        assert_eq!(completed, iterations * readers as u64);
        assert_eq!(published, updates as u64);
        assert_eq!(
            clock.offset_state(),
            if mode == TimeWarpMode::Multi {
                TimeOffsetState::Volatile
            } else {
                TimeOffsetState::Final
            }
        );
        println!(
            "mode={mode:?} readers={readers} worker_cpus={cpus:?} reader_iterations={iterations} work_digest={}",
            completed + published
        );
    });
}

fn bind_worker(cpus: Option<&[usize]>, index: usize) {
    #[cfg(target_os = "linux")]
    if let Some(cpus) = cpus {
        let cpu = cpus[index];
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
        let mut mask = rustix::thread::CpuSet::new();
        mask.set(cpu);
        rustix::thread::sched_setaffinity(None, &mask).unwrap();
        assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
    }
    #[cfg(not(target_os = "linux"))]
    let _ = (cpus, index);
}
