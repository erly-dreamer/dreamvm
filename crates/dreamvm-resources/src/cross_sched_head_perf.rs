//! Actual channel head withdrawal, preparation, refusal and retirement.
use super::*;
use std::hint::black_box;
use std::sync::Barrier;

fn publish(sender: &Sender<u64>, first: u64, depth: u64, prepared: bool) {
    for entry in first..first + depth {
        if prepared {
            let mut batch = PreparedOwnedBatch::try_with_capacity(1).unwrap();
            batch.push_prepared(entry);
            assert!(sender.commit_prepared(batch).is_ok());
        } else {
            sender.send(entry);
        }
    }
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
    assert!(depth > 0 && rounds > 0 && matches!(threads, 1 | 4));
    assert_eq!(cpus.len(), threads);
    assert!(matches!(
        kind.as_str(),
        "ordinary" | "prepared" | "refusal" | "drain"
    ));
    let start = Barrier::new(threads);
    std::thread::scope(|scope| {
        let mut workers = Vec::new();
        for index in 0..threads {
            let start = &start;
            let kind = &kind;
            let cpus = &cpus;
            workers.push(scope.spawn(move || {
                let mut set = rustix::thread::CpuSet::new();
                set.set(cpus[index]);
                rustix::thread::sched_setaffinity(None, &set).unwrap();
                let (sender, receiver) = Channel::new();
                start.wait();
                let mut digest = 0u64;
                for round in 0..rounds {
                    let first = round * depth;
                    publish(&sender, first, depth, kind == "prepared");
                    if kind == "drain" {
                        for expected in first..first + depth {
                            // Full-drain control uses the owning iterator below.
                            digest = digest.wrapping_add(expected);
                        }
                        let values: Vec<_> = receiver.drain_owned().collect();
                        assert_eq!(values, (first..first + depth).collect::<Vec<_>>());
                    } else {
                        for expected in first..first + depth {
                            let value = black_box(&receiver).take_front().unwrap();
                            assert_eq!(value, expected);
                            if kind == "refusal" {
                                receiver.restore_front(value);
                                assert_eq!(receiver.take_front(), Some(expected));
                            }
                            digest = digest.wrapping_add(value);
                        }
                    }
                    assert!(receiver.is_empty());
                    assert!(receiver.take_front().is_none());
                }
                let entries = depth * rounds;
                assert_eq!(digest, entries.wrapping_mul(entries - 1) / 2);
                digest
            }));
        }
        let digest: u64 = workers.into_iter().map(|w| w.join().unwrap()).sum();
        println!(
            "kind={kind} depth={depth} rounds={rounds} threads={threads} work_digest={digest}"
        );
    });
}
