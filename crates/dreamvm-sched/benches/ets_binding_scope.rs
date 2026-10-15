//! Real ETS match-binding entries through the canonical VM test composition.
//!
//! Each worker owns an independent VM. This measures complete fixture entries,
//! including setup and retirement, rather than a shared-VM application workload.

#[cfg(all(target_os = "linux", not(loom)))]
fn main() {
    use std::sync::mpsc;
    use std::time::Duration;

    // Freeze metadata checks the linked library's ordinary cfg and features.
    const { assert!(!cfg!(feature = "test-observability")) };
    let read = |name: &str| std::env::var(name).unwrap();
    let work = read("DREAM_ETS_BINDING_WORK");
    assert!(matches!(work.as_str(), "match" | "control"));
    let rounds: usize = read("DREAM_ETS_BINDING_ROUNDS").parse().unwrap();
    let rows: usize = read("DREAM_ETS_BINDING_ROWS").parse().unwrap();
    let retained: usize = read("DREAM_ETS_BINDING_RETAINED").parse().unwrap();
    let collect = match read("DREAM_ETS_BINDING_GC").as_str() {
        "0" => false,
        "1" => true,
        _ => panic!("GC must be 0 or 1"),
    };
    let cpus: Vec<usize> = read("DREAM_ETS_BINDING_CPUS")
        .split(',')
        .map(|value| value.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(rounds > 0 && rounds <= 16_777_216 && rounds.is_multiple_of(cpus.len()));
    assert!((1..=64).contains(&rows));
    assert!(retained <= 4096);
    assert!(work == "match" || (rows == 1 && retained == 0 && !collect));
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let per_worker = rounds / cpus.len();
    let (report, events) = mpsc::channel();
    #[derive(Debug, PartialEq, Eq)]
    enum Phase {
        Ready,
        Done,
        Failed,
    }
    let phase = |expected| {
        for _ in &cpus {
            assert_eq!(
                events.recv_timeout(Duration::from_secs(30)).unwrap(),
                expected,
            );
        }
    };
    let digests = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for &cpu in &cpus {
            let (send, command) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let work = &work;
            workers.push(scope.spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut affinity = rustix::thread::CpuSet::new();
                    affinity.set(cpu);
                    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    let mut harness = dreamvm_test_harness::Harness::new();
                    harness.load_fixture("otp/ets").unwrap();
                    harness.load_fixture("ets_binding_scope_probe").unwrap();
                    report.send(Phase::Ready).unwrap();
                    command.recv_timeout(Duration::from_secs(30)).unwrap();
                    let small = |value: usize| {
                        if let Ok(value) = u8::try_from(value) {
                            erly_etf::Term::SmallInteger(value)
                        } else {
                            erly_etf::Term::Integer(i32::try_from(value).unwrap())
                        }
                    };
                    if work == "match" {
                        let arguments = [
                            small(per_worker),
                            small(rows),
                            small(retained),
                            erly_etf::Term::Atom(erly_symbols::Atom::known(if collect {
                                "true"
                            } else {
                                "false"
                            })),
                        ];
                        std::hint::black_box(&mut harness)
                            .call("ets_binding_scope_probe", "run", &arguments)
                            .expect_value(erly_etf::Term::Tuple(vec![
                                small(per_worker),
                                small(rows),
                                small(retained),
                            ]));
                    } else {
                        std::hint::black_box(&mut harness)
                            .call("ets_binding_scope_probe", "control", &[small(per_worker)])
                            .expect_value(small(per_worker));
                    }
                    // VM and scheduler-owned state retire on the final worker.
                    drop(harness);
                    report.send(Phase::Done).unwrap();
                    per_worker.checked_mul(rows).unwrap()
                }));
                match outcome {
                    Ok(digest) => digest,
                    Err(panic) => {
                        let _ = report.send(Phase::Failed);
                        std::panic::resume_unwind(panic);
                    }
                }
            }));
        }
        phase(Phase::Ready);
        for command in &commands {
            command.send(()).unwrap();
        }
        phase(Phase::Done);
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let digest: usize = digests.into_iter().sum();
    assert_eq!(digest, rounds.checked_mul(rows).unwrap());
    println!(
        "work={work} rounds={rounds} rows={rows} retained={retained} gc={collect} owners={} cpus={cpus:?}",
        cpus.len(),
    );
    println!("work_digest={digest}");
}

#[cfg(not(all(target_os = "linux", not(loom))))]
fn main() {
    panic!("ETS binding comparison requires Linux without loom");
}
