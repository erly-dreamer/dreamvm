//! Private fixed-work qualification of the actual lifecycle wake epilogue.
use super::*;
use std::hint::black_box;
use std::sync::Barrier;

#[test]
#[ignore = "fixed-work release lifecycle wake qualification"]
fn fixed_work() {
    let iterations: u64 = std::env::var("DREAM_LIFECYCLE_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_LIFECYCLE_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(iterations > 0 && matches!(threads, 1 | 4));
    let case = std::env::var("DREAM_LIFECYCLE_CASE").unwrap();
    assert!(matches!(
        case.as_str(),
        "empty" | "slot" | "debt" | "publication" | "reservation"
    ));
    assert!(case != "reservation" || threads == 1);
    let cpus: Vec<usize> = std::env::var("DREAM_LIFECYCLE_CPUS")
        .unwrap()
        .split(',')
        .map(|value| value.parse().unwrap())
        .collect();
    assert_eq!(cpus.len(), threads);
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(index, cpu)| !cpus[..index].contains(cpu))
    );
    let control = Arc::new(TraceLifecycleControl::new(threads));
    let barrier = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::with_capacity(threads);
        for index in 0..threads {
            let control = Arc::clone(&control);
            let barrier = &barrier;
            let cpus = &cpus;
            let case = &case;
            workers.push(scope.spawn(move || {
                let mut affinity = rustix::thread::CpuSet::new();
                assert!(cpus[index] < rustix::thread::CpuSet::MAX_CPU);
                affinity.set(cpus[index]);
                rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                assert!(
                    rustix::thread::sched_getaffinity(None)
                        .unwrap()
                        .is_set(cpus[index])
                );
                barrier.wait();
                for _ in 0..iterations {
                    match case.as_str() {
                        "empty" => {}
                        "slot" => {
                            // Mirror the real slot restoration guard's retained
                            // Arc, flush-before-owner-drop ordering included.
                            let restored_owner = Arc::clone(&control);
                            restored_owner.flush_wake_after_restore();
                            drop(restored_owner);
                            continue;
                        }
                        // Isolate the actual notification branch without
                        // attributing a producer's mutex/owner work to flush.
                        "debt" => control.wake_pending.store(true, Ordering::Release),
                        "publication" => drop(control.try_admit().unwrap()),
                        "reservation" => drop(control.try_reserve().unwrap()),
                        _ => unreachable!(),
                    }
                    black_box(&*control).flush_wake_after_restore();
                }
                iterations
            }));
        }
        let completed: u64 = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .sum();
        assert_eq!(completed, iterations * threads as u64);
        control.flush_wake_after_restore();
        assert!(!control.wake_pending.load(Ordering::Acquire));
        assert_eq!(control.phase(), Phase::Open);
        assert_eq!(control.state.lock().unwrap().admitted, 0);
        println!("case={case} threads={threads} iterations={iterations} work_digest={completed}");
    });
}
