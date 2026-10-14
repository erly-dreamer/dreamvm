//! Private fixed-work qualification of the owning native VM clock.
use super::*;
use std::hint::black_box;
use std::sync::{Arc, Barrier};

#[test]
fn read_lock_peer_keeps_admission_exclusive_and_rejects_original_stale_proposal() {
    let clock = VmClock::from_sample(
        TimeWarpMode::Multi,
        HostSample {
            monotonic: 0,
            system: 100 * SECOND,
        },
        1,
    )
    .unwrap();
    let host = HostSample {
        monotonic: 2 * SECOND,
        system: 107 * SECOND,
    };
    let update = clock.prepare_at(host, false).unwrap().unwrap();
    let guard = clock
        .admit_with_host(update, || Ok(host.monotonic))
        .unwrap();
    assert!(clock.state.try_read().is_err());
    assert!(clock.state.try_write().is_err());
    drop(guard);
    assert_eq!(clock.read_state().unwrap().generation, 0);
    assert_eq!(
        clock.observe_at(host.monotonic).unwrap().offset_ns,
        100 * SECOND
    );
    let first = clock.prepare_at(host, false).unwrap().unwrap();
    let second = clock.prepare_at(host, false).unwrap().unwrap();
    let identity = Arc::clone(&second.clock_identity);
    let expected = second.state;
    clock
        .commit_with_host(first, || Ok(host.monotonic))
        .unwrap();
    let rejected = clock
        .admit_with_host(second, || panic!("stale admission must not sample host"))
        .err()
        .unwrap();
    assert_eq!(rejected.reason, ClockError::StaleUpdate);
    assert_eq!(rejected.update.generation, 0);
    assert!(Arc::ptr_eq(&rejected.update.clock_identity, &identity));
    assert_eq!(rejected.update.state.host_anchor, expected.host_anchor);
    assert_eq!(rejected.update.state.offset, expected.offset);
    assert_eq!(rejected.update.state.next_check, expected.next_check);
    assert_eq!(clock.read_state().unwrap().generation, 1);
    assert_eq!(
        clock.observe_at(host.monotonic).unwrap().offset_ns,
        105 * SECOND
    );
}

#[cfg(any(unix, windows))]
#[test]
fn native_readers_allow_updates_and_finalization_without_losing_monotonic_values() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};
    for mode in [TimeWarpMode::No, TimeWarpMode::Single, TimeWarpMode::Multi] {
        let clock = Arc::new(VmClock::new(mode).unwrap());
        let stop = AtomicBool::new(false);
        let ready = Barrier::new(5);
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let mut readers = Vec::new();
            for _ in 0..4 {
                let clock = Arc::clone(&clock);
                let stop = &stop;
                let ready = &ready;
                readers.push(scope.spawn(move || {
                    let mut previous = i64::MIN;
                    ready.wait();
                    while !stop.load(Ordering::Acquire) {
                        let observation = clock.observe().unwrap();
                        assert!(observation.monotonic_ns >= previous);
                        assert_eq!(
                            observation.system_ns,
                            observation.monotonic_ns + observation.offset_ns
                        );
                        previous = observation.monotonic_ns;
                        black_box(clock.time_until_update().unwrap());
                        black_box(clock.prepare_update().unwrap());
                    }
                    previous
                }));
            }
            let clock = Arc::clone(&clock);
            let ready = &ready;
            let writer = scope.spawn(move || {
                let mut maximum = Duration::ZERO;
                ready.wait();
                for index in 0..100 {
                    let start = Instant::now();
                    clock.write_state().unwrap().next_check = 0;
                    let update = clock.prepare_update().unwrap().unwrap();
                    clock.admit(update).unwrap().commit();
                    if mode == TimeWarpMode::Single && index == 50 {
                        let update = clock.prepare_finalize().unwrap();
                        assert_eq!(
                            update.prior_offset_state(),
                            Some(TimeOffsetState::Preliminary)
                        );
                        clock.admit(update).unwrap().commit();
                        assert_eq!(clock.offset_state(), TimeOffsetState::Final);
                    }
                    maximum = maximum.max(start.elapsed());
                }
                sender.send(maximum).unwrap();
            });
            // Stop the continuous readers before asserting a failed budget,
            // so a fairness failure can retire the writer and report cleanly.
            let result = receiver.recv_timeout(Duration::from_secs(2));
            stop.store(true, Ordering::Release);
            writer.join().unwrap();
            for reader in readers {
                reader.join().unwrap();
            }
            let maximum = result.expect("writer must complete while readers are active");
            println!("mode={mode:?} writer_updates=100 max_writer_transaction={maximum:?}");
        });
        assert_eq!(
            clock.read_state().unwrap().generation,
            if mode == TimeWarpMode::Single {
                101
            } else {
                100
            }
        );
    }
}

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
        let state = clock.write_state().unwrap();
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
    clock.write_state().unwrap().next_check = i64::MAX;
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
                        clock.write_state().unwrap().next_check = 0;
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

#[test]
#[ignore = "fixed-work release scoped offset and virtual clock qualification"]
#[cfg(target_os = "linux")]
fn scoped_fixed_work() {
    let iterations: u64 = std::env::var("DREAM_CLOCK_ITERS").unwrap().parse().unwrap();
    let readers: usize = std::env::var("DREAM_CLOCK_READERS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0 && matches!(readers, 1 | 4));
    let policy = std::env::var("DREAM_CLOCK_MODE").unwrap();
    let mode = match policy.as_str() {
        "no" => TimeWarpMode::No,
        "single" | "single-final" => TimeWarpMode::Single,
        "multi" => TimeWarpMode::Multi,
        _ => panic!("unknown clock policy"),
    };
    let case = std::env::var("DREAM_CLOCK_CASE").unwrap();
    assert!(matches!(case.as_str(), "offset" | "frozen" | "real"));
    let cpus: Vec<usize> = std::env::var("DREAM_CLOCK_CPUS")
        .unwrap()
        .split(',')
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(cpus.len(), readers);
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(index, cpu)| !cpus[..index].contains(cpu))
    );
    let clock = Arc::new(VmClock::new(mode).unwrap());
    if policy == "single-final" {
        clock
            .admit(clock.prepare_finalize().unwrap())
            .unwrap()
            .commit();
    }
    let offset = clock.observe().unwrap().offset_ns;
    let virtual_clock = Arc::new(crate::VirtualClock::for_vm_clock(Arc::clone(&clock)));
    virtual_clock.freeze();
    let frozen_mono = virtual_clock.mono_ns();
    let barrier = Barrier::new(readers);
    std::thread::scope(|scope| {
        let mut threads = Vec::with_capacity(readers);
        for index in 0..readers {
            let clock = Arc::clone(&clock);
            let virtual_clock = Arc::clone(&virtual_clock);
            let barrier = &barrier;
            let case = &case;
            let cpus = &cpus;
            threads.push(scope.spawn(move || {
                #[cfg(target_os = "linux")]
                {
                    let mut mask = rustix::thread::CpuSet::new();
                    assert!(cpus[index] < rustix::thread::CpuSet::MAX_CPU);
                    mask.set(cpus[index]);
                    rustix::thread::sched_setaffinity(None, &mask).unwrap();
                    assert!(
                        rustix::thread::sched_getaffinity(None)
                            .unwrap()
                            .is_set(cpus[index])
                    );
                }
                #[cfg(not(target_os = "linux"))]
                panic!("worker affinity currently qualifies Linux only");
                crate::set_vm_clock(clock);
                if case == "frozen" {
                    crate::set_virtual_clock(virtual_clock);
                }
                let mut previous = i64::MIN;
                barrier.wait();
                for _ in 0..iterations {
                    if case == "offset" {
                        let value = crate::current_vm_clock_offset().unwrap();
                        assert_eq!(black_box(value), offset);
                    } else {
                        let observation = crate::current_vm_clock_observation().unwrap().unwrap();
                        assert_eq!(observation.offset_ns, offset);
                        assert_eq!(
                            observation.system_ns,
                            observation.monotonic_ns.checked_add(offset).unwrap()
                        );
                        assert!(observation.monotonic_ns >= previous);
                        previous = observation.monotonic_ns;
                        if case == "frozen" {
                            assert_eq!(observation.monotonic_ns, frozen_mono);
                        }
                        black_box(observation);
                    }
                }
                crate::clear_virtual_clock();
                crate::restore_vm_clock(None);
                iterations
            }));
        }
        let completed: u64 = threads
            .into_iter()
            .map(|thread| thread.join().unwrap())
            .sum();
        assert_eq!(completed, iterations * readers as u64);
        println!(
            "case={case} mode={policy} readers={readers} iterations={iterations} work_digest={completed}"
        );
    });
}

#[test]
fn scoped_offset_and_frozen_pair_follow_only_committed_publication() {
    let previous_vm = crate::exchange_current_vm_clock(None);
    let previous_virtual = crate::snapshot_virtual_clock();
    crate::clear_virtual_clock();
    assert_eq!(crate::current_vm_clock_offset(), None);
    assert!(crate::current_vm_clock_observation().unwrap().is_none());
    for mode in [TimeWarpMode::No, TimeWarpMode::Single, TimeWarpMode::Multi] {
        let clock = Arc::new(
            VmClock::from_sample(
                mode,
                HostSample {
                    monotonic: 0,
                    system: 100 * SECOND,
                },
                1,
            )
            .unwrap(),
        );
        crate::set_vm_clock(Arc::clone(&clock));
        let virtual_clock = Arc::new(crate::VirtualClock::for_vm_clock(Arc::clone(&clock)));
        virtual_clock
            .mono_ns
            .store(17, std::sync::atomic::Ordering::Release);
        virtual_clock
            .enabled
            .store(true, std::sync::atomic::Ordering::Release);
        crate::set_virtual_clock(Arc::clone(&virtual_clock));
        for (host, finalize) in [
            (
                HostSample {
                    monotonic: 2 * SECOND,
                    system: 107 * SECOND,
                },
                false,
            ),
            (
                HostSample {
                    monotonic: 3 * SECOND,
                    system: 108 * SECOND,
                },
                true,
            ),
        ] {
            let prior = clock.committed_offset_ns();
            let proposal = clock.prepare_at(host, finalize).unwrap().unwrap();
            let expected = proposal.state.offset;
            assert_eq!(crate::current_vm_clock_offset(), Some(prior));
            drop(
                clock
                    .admit_with_host(proposal, || Ok(host.monotonic))
                    .unwrap(),
            );
            assert_eq!(crate::current_vm_clock_offset(), Some(prior));
            let proposal = clock.prepare_at(host, finalize).unwrap().unwrap();
            clock
                .commit_with_host(proposal, || Ok(host.monotonic))
                .unwrap();
            assert_eq!(crate::current_vm_clock_offset(), Some(expected));
            let observation = crate::current_vm_clock_observation().unwrap().unwrap();
            assert_eq!(observation.monotonic_ns, 17);
            assert_eq!(observation.offset_ns, expected);
            assert_eq!(observation.system_ns, 17 + expected);
        }
        // The frozen value and committed offset are representable even when
        // native extrapolation would overflow; neither needs that host read.
        clock.write_state().unwrap().host_anchor = i64::MIN;
        assert!(matches!(clock.observe_at(SECOND), Err(ClockError::Range)));
        assert_eq!(
            crate::current_vm_clock_observation()
                .unwrap()
                .unwrap()
                .monotonic_ns,
            17
        );
        let offset = clock.committed_offset_ns();
        virtual_clock
            .mono_ns
            .store(i64::MAX, std::sync::atomic::Ordering::Release);
        assert!(matches!(
            crate::current_vm_clock_observation(),
            Err(ClockError::Range)
        ));
        assert_eq!(crate::current_vm_clock_offset(), Some(offset));
    }
    crate::restore_vm_clock(previous_vm);
    if let Some(clock) = previous_virtual {
        crate::set_virtual_clock(clock);
    } else {
        crate::clear_virtual_clock();
    }
}

#[test]
#[ignore = "compiler layout census for the owning clock and proposals"]
fn layout_census() {
    println!(
        "state_bytes={} owner_bytes={} update_bytes={} guard_bytes={} drift_window_bytes={} optional_drift_window_bytes={}",
        std::mem::size_of::<State>(),
        std::mem::size_of::<VmClock>(),
        std::mem::size_of::<ClockUpdate>(),
        std::mem::size_of::<ClockCommitGuard<'_>>(),
        std::mem::size_of::<DriftWindow>(),
        std::mem::size_of::<Option<DriftWindow>>()
    );
}
