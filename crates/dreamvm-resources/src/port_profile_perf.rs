//! Owning journal qualification; each table retains one drain.
use super::*;
use dreamvm_term::VmIdentityDomain;
use std::hint::black_box;
use std::sync::Barrier;

fn journal() -> (Arc<PortProfileJournal>, Port, Arc<AtomicUsize>) {
    let port = VmIdentityDomain::new().mint_port(1).unwrap();
    let journal = PortProfileJournal::new(Arc::new(Notify::new()));
    let sequence = AtomicU64::new(0);
    journal.bind_timestamp(Arc::new(move || {
        Some((
            sequence.fetch_add(1, Ordering::Relaxed),
            TraceTimestampSnapshot::Now {
                mega_seconds: 0,
                seconds: 0,
                microseconds: 0,
            },
        ))
    }));
    (journal, port, Arc::new(AtomicUsize::new(0)))
}

#[test]
#[ignore = "fixed-work release port journal qualification"]
fn fixed_work() {
    let iterations: u64 = std::env::var("DREAM_PORT_PROFILE_ITERS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_PORT_PROFILE_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    let case = std::env::var("DREAM_PORT_PROFILE_CASE").unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_PORT_PROFILE_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(iterations > 0 && matches!(threads, 1 | 4));
    assert!(matches!(
        case.as_str(),
        "empty" | "populated" | "traffic" | "worker"
    ));
    assert_eq!(
        cpus.len(),
        if case == "worker" {
            2 * threads
        } else {
            threads
        }
    );
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(i, cpu)| !cpus[..i].contains(cpu))
    );
    let start = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for index in 0..threads {
            let start = &start;
            let case = &case;
            let cpus = &cpus;
            handles.push(scope.spawn(move || {
                pin(cpus[index]);
                let (journal, port, active) = journal();
                start.wait();
                if case == "worker" {
                    // One worker publishes each complete operation; the sole
                    // owner drains concurrently. Bounded queue refusal retries
                    // unchanged ownership, rather than dropping events.
                    std::thread::scope(|workers| {
                        let journal = &journal;
                        let port = &port;
                        let active = &active;
                        workers.spawn(move || {
                            pin(cpus[threads + index]);
                            for _ in 0..iterations {
                                let token = loop {
                                    if let Ok(token) =
                                        journal.reserve(port.clone(), Arc::clone(active))
                                    {
                                        break token;
                                    }
                                    std::thread::yield_now();
                                };
                                assert!(token.activate());
                                drop(token);
                            }
                        });
                        let mut next = 0;
                        while next < 2 * iterations {
                            if let Some(edge) = black_box(&**journal).front() {
                                assert_eq!(edge.sequence, next);
                                assert_eq!(edge.active, next % 2 == 0);
                                assert_eq!(edge.port, *port);
                                journal.pop();
                                next += 1;
                            } else {
                                std::hint::spin_loop();
                            }
                        }
                    });
                } else {
                    let retained = if case == "populated" {
                        let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
                        assert!(token.activate());
                        Some(token)
                    } else {
                        None
                    };
                    for iteration in 0..iterations {
                        if case == "traffic" {
                            let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
                            assert!(token.activate());
                            drop(token);
                            for expected in [2 * iteration, 2 * iteration + 1] {
                                let edge = black_box(&*journal).front().unwrap();
                                assert_eq!(edge.sequence, expected);
                                assert_eq!(edge.active, expected % 2 == 0);
                                assert_eq!(edge.port, port);
                                journal.pop();
                            }
                            assert!(journal.front().is_none());
                        } else {
                            let edge = black_box(&*journal).front();
                            assert_eq!(edge.is_some(), case == "populated");
                            if let Some(edge) = edge {
                                assert_eq!(edge.sequence, 0);
                                assert!(edge.active);
                                assert_eq!(edge.port, port);
                            }
                        }
                    }
                    drop(retained);
                    while journal.front().is_some() {
                        journal.pop();
                    }
                }
                assert!(journal.front().is_none());
                assert_eq!(active.load(Ordering::Relaxed), 0);
                assert_eq!(journal.state.lock().unwrap().reserved, 0);
                iterations
            }));
        }
        let completed: u64 = handles.into_iter().map(|h| h.join().unwrap()).sum();
        assert_eq!(completed, iterations * threads as u64);
        println!("case={case} threads={threads} iterations={iterations} work_digest={completed}");
    });
}

fn pin(cpu: usize) {
    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
}
