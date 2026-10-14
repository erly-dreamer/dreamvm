//! Private fixed-work qualification of the owning native VM clock.
use super::*;
use std::hint::black_box;
use std::sync::{Arc, Barrier};

#[test]
#[ignore = "fixed-work release clock qualification"]
fn native_fixed_work() {
    let iterations: u64 = std::env::var("DREAM_CLOCK_ITERS")
        .unwrap_or_else(|_| "200000".into())
        .parse()
        .unwrap();
    assert!(iterations > 0);
    let readers: usize = std::env::var("DREAM_CLOCK_READERS")
        .unwrap_or_else(|_| "1".into())
        .parse()
        .unwrap();
    assert!(matches!(readers, 1 | 4));
    let cpus: Option<Vec<usize>> = std::env::var("DREAM_CLOCK_CPUS")
        .ok()
        .map(|value| value.split(',').map(|cpu| cpu.parse().unwrap()).collect());
    if let Some(cpus) = &cpus {
        assert_eq!(cpus.len(), readers);
        assert!(
            cpus.iter()
                .enumerate()
                .all(|(index, cpu)| !cpus[..index].contains(cpu))
        );
        #[cfg(not(target_os = "linux"))]
        panic!("worker affinity currently qualifies Linux only");
    }
    let policy = std::env::var("DREAM_CLOCK_MODE").unwrap_or_else(|_| "multi".into());
    let mode = match policy.as_str() {
        "no" => TimeWarpMode::No,
        "single" | "single-final" => TimeWarpMode::Single,
        "multi" => TimeWarpMode::Multi,
        _ => panic!("unknown clock policy"),
    };
    let case = std::env::var("DREAM_CLOCK_CASE").unwrap_or_else(|_| "mixed".into());
    assert!(matches!(
        case.as_str(),
        "observe" | "wait" | "poll" | "mixed" | "due" | "mono-source" | "wall-source"
    ));
    assert!(case != "due" || readers == 1);
    let clock = Arc::new(VmClock::new(mode).unwrap());
    if policy == "single-final" {
        clock
            .admit(clock.prepare_finalize().unwrap())
            .unwrap()
            .commit();
        assert_eq!(clock.offset_state(), TimeOffsetState::Final);
    }
    // Ordinary rows remain not due throughout fixed work; the due control
    // explicitly re-arms the owning correction boundary once per iteration.
    clock.state.lock().unwrap().next_check = i64::MAX;
    let barrier = Arc::new(Barrier::new(readers));
    std::thread::scope(|scope| {
        let mut threads = Vec::with_capacity(readers);
        for index in 0..readers {
            let clock = Arc::clone(&clock);
            let barrier = Arc::clone(&barrier);
            let case = &case;
            let cpus = &cpus;
            threads.push(scope.spawn(move || {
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
                let _ = (index, cpus);
                let mut previous = i64::MIN;
                barrier.wait();
                for _ in 0..iterations {
                    if matches!(case.as_str(), "observe" | "mixed") {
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
                    }
                    if matches!(case.as_str(), "wait" | "mixed") {
                        assert!(!black_box(clock.time_until_update().unwrap()).is_zero());
                    }
                    if matches!(case.as_str(), "poll" | "mixed") {
                        assert!(black_box(clock.prepare_update().unwrap()).is_none());
                    }
                    if case == "due" {
                        clock.state.lock().unwrap().next_check = 0;
                        let update = clock.prepare_update().unwrap().expect("forced due check");
                        black_box(update.offset_change());
                        clock.admit(update).unwrap().commit();
                    }
                    if matches!(case.as_str(), "mono-source" | "wall-source") {
                        let source = clock.host_time_source(case == "mono-source").unwrap();
                        assert!(source.resolution > 0);
                        black_box(source);
                    }
                }
                iterations
            }));
        }
        let completed: u64 = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();
        assert_eq!(completed, iterations * readers as u64);
        println!(
            "case={case} mode={policy} readers={readers} worker_cpus={cpus:?} iterations={iterations} work_digest={completed}"
        );
    });
}
