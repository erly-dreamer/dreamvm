//! Owning journal fixed-work qualification (Linux CPU pinning); each table retains one drain.
use super::*;
use std::hint::black_box;
use std::sync::Barrier;

use super::behaviour::{CloseOnUnwind, journal};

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
        "empty" | "populated" | "traffic" | "worker" | "parked"
    ));
    assert_eq!(
        cpus.len(),
        if matches!(case.as_str(), "worker" | "parked") {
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
                if matches!(case.as_str(), "worker" | "parked") {
                    // One worker publishes each complete operation; the sole
                    // owner drains concurrently. Bounded queue refusal retries
                    // unchanged ownership, rather than dropping events.
                    std::thread::scope(|workers| {
                        let journal = &journal;
                        let port = &port;
                        let active = &active;
                        let _close_on_unwind = CloseOnUnwind(journal);
                        workers.spawn(move || {
                            pin(cpus[threads + index]);
                            if case == "parked" {
                                let runtime = tokio::runtime::Builder::new_current_thread()
                                    .build()
                                    .unwrap();
                                runtime.block_on(async {
                                    for _ in 0..iterations {
                                        let Some(token) =
                                            journal.reserve_reader(port, active).await
                                        else {
                                            return;
                                        };
                                        assert!(token.activate());
                                        drop(token);
                                    }
                                });
                                return;
                            }
                            for _ in 0..iterations {
                                let token = loop {
                                    if let Ok(token) =
                                        journal.reserve(port.clone(), Arc::clone(active))
                                    {
                                        break token;
                                    }
                                    if journal
                                        .state
                                        .lock()
                                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                                        .closed
                                    {
                                        return;
                                    }
                                    std::thread::yield_now();
                                };
                                assert!(token.activate());
                                drop(token);
                            }
                        });
                        if case == "parked" {
                            let runtime = tokio::runtime::Builder::new_current_thread()
                                .enable_time()
                                .build()
                                .unwrap();
                            let mut empty_checks = 0;
                            let result = runtime.block_on(async {
                                tokio::time::timeout(std::time::Duration::from_secs(30), async {
                                    let mut next = 0;
                                    while next < 2 * iterations {
                                        let notified = journal.notify.notified();
                                        tokio::pin!(notified);
                                        notified.as_mut().enable();
                                        while let Some(edge) = black_box(&**journal).front() {
                                            assert_eq!(edge.sequence, next);
                                            assert_eq!(edge.active, next % 2 == 0);
                                            assert_eq!(edge.port, *port);
                                            journal.pop();
                                            next += 1;
                                        }
                                        if next < 2 * iterations {
                                            empty_checks += 1;
                                            notified.await;
                                        }
                                    }
                                })
                                .await
                            });
                            // Unblock an admitted reader on diagnostic timeout
                            // before scoped thread joining propagates the failure.
                            if result.is_err() {
                                journal.close_and_cancel();
                            }
                            assert!(result.is_ok(), "parked profile drain completes");
                            println!("owner={index} empty_await_attempts={empty_checks}");
                        } else {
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
    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
}

#[test]
#[ignore = "owning journal shallow storage census"]
fn layout_census() {
    println!(
        "journal_bytes={} state_bytes={}",
        std::mem::size_of::<PortProfileJournal>(),
        std::mem::size_of::<JournalState>()
    );
}
