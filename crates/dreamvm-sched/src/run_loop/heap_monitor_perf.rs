// Complete ordinary scheduler work for the post-GC monitor observation.
use super::*;
use crate::{EntryPoint, SchedulerSet};
use std::sync::mpsc;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum Work {
    Tail,
    Yield,
    Allocate,
    SelfGc,
}
impl Work {
    fn fixture(self) -> (&'static str, &'static str) {
        match self {
            Self::Tail => ("jit_tailchain", "run"),
            Self::Yield => ("selected_yield_settlement", "tail"),
            Self::Allocate => ("alloc_pressure_probe", "aot_run"),
            Self::SelfGc => ("selected_self_gc_settlement", "tail_gc"),
        }
    }
}
#[derive(Debug, PartialEq)]
enum Phase {
    Ready,
    Done,
    Failed,
}
#[derive(Debug, PartialEq)]
enum Command {
    Run,
    Stop,
}
const DEADLINE: Duration = Duration::from_secs(10);
fn expect(events: &mpsc::Receiver<Phase>, phase: Phase, count: usize) {
    for _ in 0..count {
        assert_eq!(
            events.recv_timeout(DEADLINE).expect("worker deadline"),
            phase
        );
    }
}

fn run(work: Work, total: usize, cpus: &[usize], pin: bool) -> (u64, Vec<u64>) {
    assert!(total > 0 && !cpus.is_empty() && total.is_multiple_of(cpus.len()));
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let schedulers = SchedulerSet::build(
        Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap(),
        cpus.len(),
    )
    .into_schedulers();
    std::thread::scope(|scope| {
        let (report, events) = mpsc::channel();
        let mut commands = Vec::new();
        let mut handles = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(cpus).enumerate() {
            let (send, control) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            handles.push(scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if pin {
                        let mut affinity = rustix::thread::CpuSet::new();
                        affinity.set(cpu);
                        rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                        assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    }
                    scheduler.claim_test_resident_home();
                    let (fixture, function) = work.fixture();
                    if index == 0 {
                        let prepared = super::tests::prepared_fixture(&scheduler, fixture);
                        scheduler
                            .activate_portable_module(prepared.candidate)
                            .unwrap();
                    }
                    report.send(Phase::Ready).unwrap();
                    assert_eq!(control.recv_timeout(DEADLINE).unwrap(), Command::Run);
                    let module = scheduler.atom_table().intern(fixture).unwrap();
                    let activated = scheduler
                        .env
                        .modules
                        .acquire_current_dispatch(&module)
                        .unwrap();
                    let function = scheduler.atom_table().intern(function).unwrap();
                    let count = total / cpus.len();
                    let before = scheduler.logical_slot_clock;
                    #[cfg(feature = "test-observability")]
                    let gc_before = scheduler
                        .gc_root_observation
                        .snapshot()
                        .running_process_collections();
                    let mut digest = 0u64;
                    let rounds = if matches!(work, Work::Tail) { 1 } else { count };
                    for _ in 0..rounds {
                        let args = if matches!(work, Work::Tail) {
                            vec![OwnedTerm::portable_small(i64::try_from(count).unwrap()).unwrap()]
                        } else {
                            vec![]
                        };
                        let pid = scheduler.spawn_activated_module(
                            activated.clone(),
                            EntryPoint {
                                function: function.clone(),
                                args,
                            },
                            SpawnOpts::default(),
                        );
                        let value =
                            dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
                        use erly_etf::Term;
                        match work {
                            Work::Tail | Work::Allocate => {
                                let n = match value {
                                    Term::SmallInteger(n) => u64::from(n),
                                    Term::Integer(n) => u64::try_from(n).unwrap(),
                                    other => panic!("expected integer, got {other:?}"),
                                };
                                assert_eq!(
                                    n,
                                    if matches!(work, Work::Tail) {
                                        count as u64
                                    } else {
                                        20_000
                                    }
                                );
                                digest += n;
                            }
                            Work::Yield | Work::SelfGc => {
                                assert_eq!(value, Term::Atom(erly_symbols::Atom::known("true")));
                                digest += 1;
                            }
                        }
                    }
                    let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                    assert!(slots > 0);
                    #[cfg(feature = "test-observability")]
                    {
                        let collections = scheduler
                            .gc_root_observation
                            .snapshot()
                            .running_process_collections()
                            - gc_before;
                        println!("owner={index} collections={collections} slots={slots}");
                        if matches!(work, Work::Allocate | Work::SelfGc) {
                            assert!(collections > 0, "collecting control must collect");
                        } else {
                            assert!(
                                collections < slots,
                                "target control must include noncollecting slots"
                            );
                        }
                    }
                    report.send(Phase::Done).unwrap();
                    assert_eq!(control.recv_timeout(DEADLINE).unwrap(), Command::Stop);
                    (digest, slots)
                }));
                match result {
                    Ok(value) => value,
                    Err(incident) => {
                        let _ = report.send(Phase::Failed);
                        std::panic::resume_unwind(incident);
                    }
                }
            }));
        }
        drop(report);
        expect(&events, Phase::Ready, cpus.len());
        for send in &commands {
            send.send(Command::Run).unwrap();
        }
        expect(&events, Phase::Done, cpus.len());
        for send in &commands {
            send.send(Command::Stop).unwrap();
        }
        let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
        (
            results.iter().map(|r| r.0).sum(),
            results.into_iter().map(|r| r.1).collect(),
        )
    })
}

#[test]
fn actual_yield_and_collection_controls_return_their_results() {
    for (work, total) in [
        (Work::Tail, 4096),
        (Work::Yield, 16),
        (Work::Allocate, 4),
        (Work::SelfGc, 16),
    ] {
        run(work, total, &[0], false);
        run(work, total, &[0, 1, 2, 3], false);
    }
}

#[test]
#[ignore = "fixed-work GC monitor heap observation release qualification"]
fn fixed_work() {
    let work = match std::env::var("DREAM_HEAP_MONITOR_WORK").unwrap().as_str() {
        "tail" => Work::Tail,
        "yield" => Work::Yield,
        "allocate" => Work::Allocate,
        "self-gc" => Work::SelfGc,
        _ => panic!("unknown work"),
    };
    let total: usize = std::env::var("DREAM_HEAP_MONITOR_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_HEAP_MONITOR_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let (digest, slots) = run(work, total, &cpus, true);
    println!("logical_slots_by_owner={slots:?}");
    println!("work_digest={total}:{digest}:{}", slots.iter().sum::<u64>());
}
