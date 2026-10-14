//! Private fixed-work qualification of the owning native VM clock.
use super::*;
use std::hint::black_box;
use std::sync::{Arc, Barrier};

#[cfg(unix)]
#[test]
fn native_source_info_preserves_requested_provider_metadata() {
    let clock = VmClock::new(TimeWarpMode::Multi).unwrap();
    for monotonic in [true, false] {
        let source = clock.host_time_source(monotonic).unwrap();
        assert_eq!(source.function, "clock_gettime");
        assert_eq!(
            source.clock_id,
            Some(if monotonic {
                "CLOCK_MONOTONIC"
            } else {
                "CLOCK_REALTIME"
            })
        );
        assert!(source.resolution > 0);
        assert_eq!(
            source.used_resolution,
            monotonic.then_some(source.resolution)
        );
        assert!(source.time_ns > 0);
    }
}

#[cfg(unix)]
#[test]
fn native_provider_admission_keeps_unused_wall_failures_out_of_reads() {
    use std::cell::RefCell;
    for mode in [TimeWarpMode::No, TimeWarpMode::Single, TimeWarpMode::Multi] {
        let clock = VmClock::from_sample(
            mode,
            HostSample {
                monotonic: 0,
                system: 100 * SECOND,
            },
            1,
        )
        .unwrap();
        let state = clock.state.lock().unwrap();
        let calls = RefCell::new(Vec::new());
        let mono = || {
            calls.borrow_mut().push("mono");
            Ok(SECOND)
        };
        let wall = || {
            calls.borrow_mut().push("wall");
            Err(ClockError::Range)
        };
        assert!(
            clock
                .prepare_from_sources(&state, mono, wall)
                .unwrap()
                .is_none()
        );
        assert_eq!(*calls.borrow(), ["mono"]);
        calls.borrow_mut().clear();
        let mono = || {
            calls.borrow_mut().push("mono");
            Ok(2 * SECOND)
        };
        let wall = || {
            calls.borrow_mut().push("wall");
            Err(ClockError::Range)
        };
        assert!(matches!(
            clock.prepare_from_sources(&state, mono, wall),
            Err(ClockError::Range)
        ));
        assert_eq!(*calls.borrow(), ["mono", "wall"]);
        assert_eq!(state.generation, 0);
        assert_eq!(state.offset, 100 * SECOND);
        assert_eq!(state.host_anchor, 0);
        // Paired construction/finalization still needs wall qualification,
        // independently of whether the mode has already finalized its offset.
        for preliminary in [false, true] {
            let mut original = *state;
            original.preliminary = preliminary;
            assert!(matches!(
                paired_sources(|| Ok(SECOND), || Err(ClockError::Range)),
                Err(ClockError::Range)
            ));
            let host = paired_sources(|| Ok(SECOND), || Ok(101 * SECOND)).unwrap();
            let update = clock.prepare_from(&original, host, true).unwrap().unwrap();
            assert_eq!(
                update.state.preliminary,
                mode != TimeWarpMode::Single && preliminary
            );
            assert_eq!(update.state.offset, 100 * SECOND);
            assert_eq!(
                update.offset_change(),
                (mode == TimeWarpMode::Single && preliminary).then_some(OffsetChange {
                    previous_ns: 100 * SECOND,
                    current_ns: 100 * SECOND,
                })
            );
            assert_eq!(
                update.prior_offset_state(),
                Some(match mode {
                    TimeWarpMode::No => TimeOffsetState::Final,
                    TimeWarpMode::Multi => TimeOffsetState::Volatile,
                    TimeWarpMode::Single if preliminary => TimeOffsetState::Preliminary,
                    TimeWarpMode::Single => TimeOffsetState::Final,
                })
            );
        }
        assert_eq!(observation(&state, SECOND).unwrap().offset_ns, 100 * SECOND);
    }
}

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
