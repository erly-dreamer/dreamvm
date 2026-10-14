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
fn reserved_credits_and_disabled_capture_do_not_hide_captured_edges() {
    let enabled = Arc::new(AtomicBool::new(false));
    let source_enabled = Arc::clone(&enabled);
    let sequence = AtomicU64::new(0);
    let journal = PortProfileJournal::new(Arc::new(Notify::new()));
    journal.bind_timestamp(Arc::new(move || {
        source_enabled.load(Ordering::Acquire).then(|| {
            (
                sequence.fetch_add(1, Ordering::Relaxed),
                TraceTimestampSnapshot::Now {
                    mega_seconds: 0,
                    seconds: 0,
                    microseconds: 0,
                },
            )
        })
    }));
    let port = VmIdentityDomain::new().mint_port(1).unwrap();
    let active = Arc::new(AtomicUsize::new(0));
    let reserved = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
    assert!(journal.front().is_none());
    assert!(!reserved.activate());
    drop(reserved);
    assert!(journal.front().is_none());
    enabled.store(true, Ordering::Release);
    let token = journal.reserve(port, Arc::clone(&active)).unwrap();
    assert!(token.activate());
    drop(token);
    enabled.store(false, Ordering::Release);
    for expected in 0..2 {
        let edge = journal
            .front()
            .expect("already captured edge survives disabling");
        assert_eq!(edge.sequence, expected);
        assert_eq!(edge.active, expected == 0);
        journal.pop();
    }
    assert!(journal.front().is_none());
    assert_eq!(journal.state.lock().unwrap().reserved, 0);
}

#[test]
fn full_journal_refuses_without_consuming_worker_credits() {
    let (journal, port, active) = journal();
    for _ in 0..PortProfileJournal::MAX_EDGES / 2 {
        let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
        assert!(token.activate());
        drop(token);
    }
    assert!(journal.reserve(port.clone(), Arc::clone(&active)).is_err());
    assert_eq!(active.load(Ordering::Relaxed), 0);
    assert_eq!(journal.state.lock().unwrap().reserved, 0);
    for sequence in 0..PortProfileJournal::MAX_EDGES {
        assert_eq!(journal.front().unwrap().sequence, sequence as u64);
        journal.pop();
    }
    assert!(journal.front().is_none());
    let original = journal.reserve(port, active).unwrap();
    assert!(original.activate());
    drop(original);
    assert_eq!(
        journal.front().unwrap().sequence,
        PortProfileJournal::MAX_EDGES as u64
    );
    journal.close_and_cancel();
    assert!(journal.front().is_none());
}

#[test]
fn cancel_unwind_retains_the_remaining_queue() {
    let (journal, port, active) = journal();
    let token = journal.reserve(port, active).unwrap();
    assert!(token.activate());
    drop(token);
    let cancelled = Arc::new(AtomicU64::new(0));
    let calls = Arc::clone(&cancelled);
    journal.bind_cancel(Arc::new(move |_| {
        if calls.fetch_add(1, Ordering::Relaxed) == 0 {
            panic!("injected cancel unwind");
        }
    }));
    assert!(
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| journal.close_and_cancel()))
            .is_err()
    );
    assert_eq!(
        journal
            .front()
            .expect("remaining edge after cancellation unwind")
            .sequence,
        1
    );
    journal.close_and_cancel();
    assert!(journal.front().is_none());
    assert_eq!(cancelled.load(Ordering::Relaxed), 2);
}

#[test]
fn enabled_owner_waiter_observes_worker_publication() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let (journal, port, active) = journal();
    let start = Barrier::new(2);
    let published = Barrier::new(2);
    let mut valid = true;
    std::thread::scope(|scope| {
        let journal = &journal;
        let start = &start;
        let published = &published;
        scope.spawn(move || {
            for _ in 0..2000 {
                let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
                start.wait();
                assert!(token.activate());
                drop(token);
                published.wait();
            }
        });
        for iteration in 0..2000 {
            let mut waiter = std::pin::pin!(journal.notify.notified());
            waiter.as_mut().enable();
            valid &= journal.front().is_none();
            start.wait();
            published.wait();
            let mut context = Context::from_waker(Waker::noop());
            valid &= matches!(waiter.as_mut().poll(&mut context), Poll::Ready(()));
            for expected in [2 * iteration, 2 * iteration + 1] {
                valid &= journal
                    .front()
                    .is_some_and(|edge| edge.sequence == expected);
                journal.pop();
            }
        }
    });
    assert!(
        valid,
        "enabled notification conserves publication and FIFO progress"
    );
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

struct CloseOnUnwind<'a>(&'a PortProfileJournal);
impl Drop for CloseOnUnwind<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.close_and_cancel();
        }
    }
}

#[test]
fn owner_unwind_releases_capacity_waiting_reader() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let (journal, port, active) = journal();
    for _ in 0..PortProfileJournal::MAX_EDGES / 2 {
        let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
        assert!(token.activate());
        drop(token);
    }
    let (started, waiting) = std::sync::mpsc::sync_channel(0);
    std::thread::scope(|scope| {
        let journal = &journal;
        let port = &port;
        let active = &active;
        let reader = scope.spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            let mut admission = std::pin::pin!(journal.reserve_reader(port, active));
            let mut context = Context::from_waker(Waker::noop());
            assert!(matches!(
                admission.as_mut().poll(&mut context),
                Poll::Pending
            ));
            started.send(()).unwrap();
            runtime
                .block_on(async {
                    tokio::time::timeout(std::time::Duration::from_secs(5), admission).await
                })
                .is_ok_and(|token| token.is_none())
        });
        waiting.recv().unwrap();
        let failed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _close_on_unwind = CloseOnUnwind(journal);
            panic!("injected owner unwind");
        }));
        assert!(failed.is_err());
        assert!(
            reader.join().unwrap(),
            "closed journal releases capacity admission"
        );
    });
    assert!(journal.front().is_none());
    assert!(journal.state.lock().unwrap().closed);
}

#[test]
fn publication_before_owner_wait_retains_a_permit() {
    use std::future::Future;
    use std::task::{Context, Poll, Waker};
    let (journal, port, active) = journal();
    for iteration in 0..2000 {
        assert!(journal.front().is_none());
        // The actual scheduler may create its wait only after the slot check.
        let token = journal.reserve(port.clone(), Arc::clone(&active)).unwrap();
        assert!(token.activate());
        drop(token);
        let mut waiter = std::pin::pin!(journal.notify.notified());
        let mut context = Context::from_waker(Waker::noop());
        assert!(matches!(
            waiter.as_mut().poll(&mut context),
            Poll::Ready(())
        ));
        for expected in [2 * iteration, 2 * iteration + 1] {
            assert_eq!(journal.front().unwrap().sequence, expected);
            journal.pop();
        }
    }
}
