//! Fixed-work qualification of HTTP plan scratch storage (Linux CPU pinning).
use super::behaviour::run_owner;
use std::sync::Barrier;

#[test]
#[ignore = "fixed-work HTTP plan scratch storage qualification"]
fn fixed_work() {
    let mode = std::env::var("DREAM_HTTP_MODE").unwrap();
    let case = std::env::var("DREAM_HTTP_CASE").unwrap();
    let iterations: usize = std::env::var("DREAM_HTTP_ITERS").unwrap().parse().unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_HTTP_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(iterations > 0 && matches!(cpus.len(), 1 | 4));
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(i, cpu)| !cpus[..i].contains(cpu))
    );
    let barrier = Barrier::new(cpus.len());
    let digests = std::thread::scope(|scope| {
        let jobs: Vec<_> = cpus
            .iter()
            .map(|&cpu| {
                let (mode, case, barrier) = (&mode, &case, &barrier);
                scope.spawn(move || {
                    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
                    let mut affinity = rustix::thread::CpuSet::new();
                    affinity.set(cpu);
                    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
                    run_owner(mode, case, iterations, barrier)
                })
            })
            .collect();
        jobs.into_iter()
            .map(|job| job.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert!(digests.iter().all(|digest| *digest == digests[0]));
    println!("work_digest={}:{}", iterations * cpus.len(), digests[0]);
}
