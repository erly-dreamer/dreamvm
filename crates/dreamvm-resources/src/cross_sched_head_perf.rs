//! Actual channel head withdrawal, preparation, refusal and retirement.
use super::*;
use std::hint::black_box;
use std::sync::Barrier;

fn publish(
    sender: &Sender<u64>,
    first: u64,
    depth: u64,
    prepared: bool,
    wake: Option<&tokio::sync::Notify>,
) {
    for entry in first..first + depth {
        if prepared {
            let mut batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
            batch.push_prepared(entry);
            assert!(sender.commit_prepared(batch).is_ok());
        } else {
            sender.send(entry);
        }
        if let Some(wake) = wake {
            wake.notify_one();
        }
    }
}

fn consume(
    receiver: &Receiver<u64>,
    first: u64,
    depth: u64,
    refusal: bool,
    concurrent: bool,
) -> u64 {
    let mut digest = 0;
    for expected in first..first + depth {
        let value = loop {
            if let Some(value) = black_box(receiver).take_front() {
                break value;
            }
            assert!(concurrent, "preloaded work retains the next head");
            std::hint::spin_loop();
        };
        assert_eq!(value, expected);
        if refusal {
            receiver.restore_front(value);
            assert_eq!(receiver.take_front(), Some(expected));
        }
        digest += value;
    }
    digest
}

fn pin(cpu: usize) {
    assert!(cpu < rustix::thread::CpuSet::MAX_CPU);
    let mut set = rustix::thread::CpuSet::new();
    set.set(cpu);
    rustix::thread::sched_setaffinity(None, &set).unwrap();
    assert!(rustix::thread::sched_getaffinity(None).unwrap().is_set(cpu));
}

#[test]
#[ignore = "fixed-work release channel head withdrawal"]
fn fixed_work() {
    let depth: u64 = std::env::var("DREAM_CHANNEL_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    let rounds: u64 = std::env::var("DREAM_CHANNEL_ROUNDS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_CHANNEL_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    let kind = std::env::var("DREAM_CHANNEL_KIND").unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_CHANNEL_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let concurrent = matches!(
        kind.as_str(),
        "worker" | "worker-refusal" | "notified" | "notified-refusal"
    );
    assert!(depth > 0 && rounds > 0 && matches!(threads, 1 | 4));
    assert_eq!(cpus.len(), if concurrent { 2 * threads } else { threads });
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(index, cpu)| !cpus[..index].contains(cpu))
    );
    assert!(matches!(
        kind.as_str(),
        "ordinary"
            | "prepared"
            | "refusal"
            | "drain"
            | "worker"
            | "worker-refusal"
            | "notified"
            | "notified-refusal"
    ));
    let entries = depth.checked_mul(rounds).unwrap();
    let expected_digest = entries.checked_mul(entries - 1).unwrap() / 2;
    let total_digest = expected_digest.checked_mul(threads as u64).unwrap();
    let start = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for index in 0..threads {
            let start = &start;
            let kind = &kind;
            let cpus = &cpus;
            workers.push(scope.spawn(move || {
                pin(cpus[index]);
                let (sender, receiver) = Channel::new();
                start.wait();
                let mut digest = 0;
                if concurrent {
                    let wake = kind.starts_with("notified").then(tokio::sync::Notify::new);
                    let runtime = wake.as_ref().map(|_| {
                        tokio::runtime::Builder::new_current_thread()
                            .build()
                            .unwrap()
                    });
                    let mut empty_probes = 0;
                    let ready = Barrier::new(2);
                    let done = Barrier::new(2);
                    std::thread::scope(|publishers| {
                        let ready = &ready;
                        let done = &done;
                        let sender = &sender;
                        let wake = wake.as_ref();
                        publishers.spawn(move || {
                            pin(cpus[threads + index]);
                            for round in 0..rounds {
                                ready.wait();
                                publish(
                                    sender,
                                    round * depth,
                                    depth,
                                    matches!(kind.as_str(), "worker-refusal" | "notified-refusal"),
                                    wake,
                                );
                                done.wait();
                            }
                        });
                        for round in 0..rounds {
                            ready.wait();
                            if let Some(wake) = wake {
                                let (completed, probes) = consume_notified(
                                    &receiver,
                                    round * depth,
                                    depth,
                                    kind == "notified-refusal",
                                    wake,
                                    runtime.as_ref().unwrap(),
                                );
                                digest += completed;
                                empty_probes += probes;
                            } else {
                                digest += consume(
                                    &receiver,
                                    round * depth,
                                    depth,
                                    kind == "worker-refusal",
                                    true,
                                );
                            }
                            done.wait();
                            assert!(receiver.is_empty());
                        }
                    });
                    if wake.is_some() {
                        println!("owner={index} notified_empty_probes={empty_probes}");
                    }
                } else {
                    for round in 0..rounds {
                        let first = round * depth;
                        publish(&sender, first, depth, kind == "prepared", None);
                        if kind == "drain" {
                            let mut drain = receiver.drain_owned();
                            for expected in first..first + depth {
                                let value = drain.next().unwrap();
                                assert_eq!(value, expected);
                                digest += value;
                            }
                            assert!(drain.next().is_none());
                        } else {
                            digest += consume(&receiver, first, depth, kind == "refusal", false);
                        }
                        assert!(receiver.is_empty());
                        assert!(receiver.take_front().is_none());
                    }
                }
                assert_eq!(digest, expected_digest);
                digest
            }));
        }
        let digest: u64 = workers.into_iter().map(|w| w.join().unwrap()).sum();
        assert_eq!(digest, total_digest);
        println!(
            "kind={kind} depth={depth} rounds={rounds} threads={threads} work_digest={digest}"
        );
    });
}

#[test]
#[ignore = "shallow channel queue and owned drain layout census"]
fn layout_census() {
    println!(
        "channel_inner_bytes={} channel_drain_bytes={} batch_queue_bytes={} batch_drain_bytes={}",
        std::mem::size_of::<ChannelInner<u64>>(),
        std::mem::size_of_val(&Channel::<u64>::new().1.drain_owned()),
        std::mem::size_of::<OwnedBatchQueue<u64>>(),
        std::mem::size_of::<OwnedBatchDrain<u64>>()
    );
    println!(
        "signal_bytes={} signal_channel_bytes={} signal_channel_drain_bytes={}",
        std::mem::size_of::<CrossSchedSignal>(),
        std::mem::size_of::<ChannelInner<CrossSchedSignal>>(),
        std::mem::size_of_val(&Channel::<CrossSchedSignal>::new().1.drain_owned())
    );
}

#[test]
#[ignore = "fixed-work release actual scheduler signal carriers"]
fn signal_fixed_work() {
    let depth: u64 = std::env::var("DREAM_CHANNEL_DEPTH")
        .unwrap()
        .parse()
        .unwrap();
    let rounds: u64 = std::env::var("DREAM_CHANNEL_ROUNDS")
        .unwrap()
        .parse()
        .unwrap();
    let threads: usize = std::env::var("DREAM_CHANNEL_THREADS")
        .unwrap()
        .parse()
        .unwrap();
    let kind = std::env::var("DREAM_CHANNEL_KIND").unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_CHANNEL_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(depth > 0 && rounds > 0 && matches!(threads, 1 | 4));
    assert_eq!(cpus.len(), threads);
    assert!(
        cpus.iter()
            .enumerate()
            .all(|(index, cpu)| !cpus[..index].contains(cpu))
    );
    assert!(matches!(
        kind.as_str(),
        "ordinary" | "prepared" | "refusal" | "drain"
    ));
    let entries = depth.checked_mul(rounds).unwrap();
    let expected = entries.checked_mul(entries - 1).unwrap() / 2;
    let total = expected.checked_mul(threads as u64).unwrap();
    let start = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut owners = Vec::new();
        for index in 0..threads {
            let cpus = &cpus;
            let kind = &kind;
            let start = &start;
            owners.push(scope.spawn(move || {
                pin(cpus[index]);
                let domain = dreamvm_term::VmIdentityDomain::new();
                let target = domain.mint_pid(1, 0).unwrap();
                let from = domain.mint_pid(2, 0).unwrap();
                let (sender, receiver) = Channel::new();
                let mut digest = 0;
                start.wait();
                for round in 0..rounds {
                    for id in round * depth..(round + 1) * depth {
                        let signal = CrossSchedSignal::Unlink {
                            target: target.clone(),
                            from: from.clone(),
                            id,
                        };
                        if kind == "prepared" {
                            let mut batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
                            batch.push_prepared(signal);
                            assert!(sender.commit_prepared(batch).is_ok());
                        } else {
                            sender.send(signal);
                        }
                    }
                    let mut full = (kind == "drain").then(|| receiver.drain_owned());
                    for expected in round * depth..(round + 1) * depth {
                        let signal = if let Some(full) = full.as_mut() {
                            full.next().unwrap()
                        } else {
                            black_box(&receiver).take_front().unwrap()
                        };
                        if kind == "refusal" {
                            receiver.restore_front(signal);
                            let signal = receiver.take_front().unwrap();
                            assert_signal(signal, expected, &target, &from);
                        } else {
                            assert_signal(signal, expected, &target, &from);
                        }
                        digest += expected;
                    }
                    assert!(full.as_mut().is_none_or(|full| full.next().is_none()));
                    assert!(receiver.is_empty());
                }
                assert_eq!(digest, expected);
                digest
            }));
        }
        let digest: u64 = owners.into_iter().map(|owner| owner.join().unwrap()).sum();
        assert_eq!(digest, total);
        println!(
            "kind={kind} depth={depth} rounds={rounds} threads={threads} signal_bytes={} work_digest={digest}",
            std::mem::size_of::<CrossSchedSignal>()
        );
    });
}

fn assert_signal(signal: CrossSchedSignal, expected: u64, target: &Pid, from: &Pid) {
    let CrossSchedSignal::Unlink {
        target: actual_target,
        from: actual_from,
        id,
    } = signal
    else {
        panic!("original unlink carrier");
    };
    assert_eq!(id, expected);
    assert_eq!(&actual_target, target);
    assert_eq!(&actual_from, from);
}

fn consume_notified(
    receiver: &Receiver<u64>,
    first: u64,
    depth: u64,
    refusal: bool,
    wake: &tokio::sync::Notify,
    runtime: &tokio::runtime::Runtime,
) -> (u64, u64) {
    let mut digest = 0;
    let mut empty_probes = 0;
    for expected in first..first + depth {
        let value = loop {
            let notified = wake.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(value) = black_box(receiver).take_front() {
                break value;
            }
            empty_probes += 1;
            runtime.block_on(notified);
        };
        assert_eq!(value, expected);
        if refusal {
            receiver.restore_front(value);
            assert_eq!(receiver.take_front(), Some(expected));
        }
        digest += value;
    }
    (digest, empty_probes)
}
