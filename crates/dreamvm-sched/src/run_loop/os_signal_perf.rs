// Private queue/slot controls; taskless recipients are constructed inputs,
// not a claim of application throughput or host signal syscall performance.
use super::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::time::{Duration, Instant};

const DEADLINE: Duration = Duration::from_secs(30);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Helper,
    Slot,
    Compute,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Occupancy {
    Empty,
    Queued,
    Claimed,
    Stream,
}
#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Retired,
    Failed,
}
#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run,
    Finish,
    Stop,
}

fn phase(events: &mpsc::Receiver<Phase>, expected: Phase, count: usize) {
    for _ in 0..count {
        assert_eq!(events.recv_timeout(DEADLINE).unwrap(), expected);
    }
}
fn command(commands: &mpsc::Receiver<Command>, expected: Command) {
    assert_eq!(commands.recv_timeout(DEADLINE).unwrap(), expected);
}
fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}
fn step(scheduler: &mut Scheduler, work: Work) {
    match work {
        Work::Helper => scheduler.drive_pending_selected_os_signal(),
        Work::Slot => {
            let result = scheduler.run_one();
            assert!(
                !matches!(result, crate::RunResult::Exception(..)),
                "{result:?}"
            );
            std::hint::black_box(result);
        }
        Work::Compute => unreachable!(),
    }
}
fn finish(scheduler: &mut Scheduler) {
    let deadline = Instant::now() + DEADLINE;
    while scheduler.env.vm_registries.os_signal_inbox.has_pending()
        || scheduler.io.pending_selected_os_signal.is_some()
    {
        assert!(Instant::now() < deadline, "final signal drain deadline");
        scheduler.drive_pending_selected_os_signal();
    }
}

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let work = match read("DREAM_SIGNAL_WORK").as_str() {
        "helper" => Work::Helper,
        "slot" => Work::Slot,
        "compute" => Work::Compute,
        _ => panic!("unknown work"),
    };
    let occupancy = match read("DREAM_SIGNAL_OCCUPANCY").as_str() {
        "empty" => Occupancy::Empty,
        "queued" => Occupancy::Queued,
        "claimed" => Occupancy::Claimed,
        "stream" => Occupancy::Stream,
        _ => panic!("unknown occupancy"),
    };
    let server = match read("DREAM_SIGNAL_SERVER").as_str() {
        "0" => false,
        "1" => true,
        _ => panic!("invalid server flag"),
    };
    let subscribers: usize = read("DREAM_SIGNAL_SUBSCRIBERS").parse().unwrap();
    let total: usize = read("DREAM_SIGNAL_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_SIGNAL_CPUS")
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(cpus.len()));
    assert!(subscribers <= 8);
    assert!(work != Work::Compute || occupancy == Occupancy::Empty);
    assert!(occupancy != Occupancy::Claimed || (!server && work != Work::Compute));
    assert!(!matches!(occupancy, Occupancy::Queued | Occupancy::Stream) || total <= 2048);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    if occupancy == Occupancy::Stream {
        assert!(allowed.is_set(6) && !cpus.contains(&6));
    }
    let primary = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .unwrap();
    let inbox = Arc::clone(&primary.env.vm_registries.os_signal_inbox);
    inbox.set_server_delivery("sigterm", server);
    let schedulers = crate::SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let published = AtomicBool::new(false);
    let count = total / cpus.len();
    let event_count = match occupancy {
        Occupancy::Empty => 0,
        Occupancy::Claimed => 1,
        _ => total,
    };
    let (report, events) = mpsc::channel();
    let results = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, control) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let published = &published;
            workers.push(scope.spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pin(cpu);
                    scheduler.kernel.claim_resident_home().unwrap();
                    let mut targets = Vec::new();
                    for _ in 0..subscribers {
                        let pid = scheduler.kernel.spawn_resident(SpawnOpts::default());
                        scheduler.kernel.with_resident_mut(&pid, |process| {
                            process.flags.arm_kernel(dreamvm_messaging::KernelMask::SIGNALS);
                        }).unwrap();
                        scheduler.kernel.state_mut().subscribe_signal(pid.clone(), "sigterm");
                        targets.push(pid);
                    }
                    if server && index == 0 {
                        let pid = scheduler.kernel.spawn_resident(SpawnOpts::default());
                        let name = scheduler.atom_table().intern("erl_signal_server").unwrap();
                        scheduler.kernel.with_resident_ops(|ops| ops.register_name(name, pid.clone())).unwrap();
                        targets.push(pid);
                    }
                    // Exercise the actual subscription-arm prefix before publishing
                    // any occurrence. Without a Tokio runtime no host watcher starts.
                    scheduler.deliver_async_io_messages();
                    if work == Work::Compute && index == 0 {
                        let repr = dreamvm_loader::parse_beam(include_bytes!("../../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam")).unwrap();
                        let module = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                        scheduler.activate_portable_module(Arc::new(module)).unwrap();
                    }
                    report.send(Phase::Ready).unwrap(); command(&control, Command::Run);
                    let before = scheduler.logical_slot_clock;
                    let mut polls = 0_u64;
                    if work == Work::Compute {
                        let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
                        let activated = scheduler.env.modules.acquire_current_dispatch(&module).unwrap();
                        let entry = crate::EntryPoint { function: scheduler.atom_table().intern("run").unwrap(), args: vec![OwnedTerm::portable_small(count as i64).unwrap()] };
                        let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());
                        let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
                        assert!(matches!(result, erly_etf::Term::Integer(n) if i64::from(n)==count as i64) || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n)==count));
                    } else if matches!(occupancy, Occupancy::Empty | Occupancy::Claimed) {
                        for _ in 0..count { step(&mut scheduler, work); polls += 1; }
                    } else {
                        let deadline = Instant::now() + DEADLINE;
                        while !published.load(Ordering::Acquire)
                            || scheduler.env.vm_registries.os_signal_inbox.has_pending()
                            || scheduler.io.pending_selected_os_signal.is_some()
                        {
                            if polls.is_multiple_of(1024) { assert!(Instant::now() < deadline, "signal workload deadline"); }
                            step(&mut scheduler, work); polls += 1;
                        }
                    }
                    let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                    report.send(Phase::Done).unwrap(); command(&control, Command::Finish);
                    finish(&mut scheduler);
                    // A sibling publication can still be in this owner's original
                    // routed inbox. Drive the production ingress/Action path before
                    // checking its mailbox, rather than treating queue retirement
                    // as proof that every destination has consumed its arrival.
                    let deadline = Instant::now() + DEADLINE;
                    loop {
                        let result = scheduler.run_one();
                        assert!(!matches!(result, crate::RunResult::Exception(..)), "{result:?}");
                        let complete = targets.iter().all(|pid| {
                            let received = scheduler.kernel.with_resident(pid, |p| p.inbox.message_len()).unwrap();
                            assert!(received <= event_count, "signal delivery duplicated a message");
                            received == event_count
                        });
                        if complete { break; }
                        assert!(Instant::now() < deadline, "destination ingress deadline");
                    }
                    let mut messages = 0;
                    let tracer_context = crate::selected_tracer_event::SelectedTracerEventContext::new(&scheduler.env);
                    for pid in &targets {
                        assert!(matches!(scheduler.kernel.drain_selected_resident_staging_with_tracer_context(pid, Some(&mut scheduler.io.port_table), &tracer_context, scheduler.id.get()), crate::process_kernel::ResidentStagedDrainOutcome::Drained { retirement_incident: false }));
                        let observed = scheduler.kernel.with_resident(pid, |p| p.inbox.message_len()).unwrap();
                        assert_eq!(observed, event_count);
                        messages += observed;
                    }
                    report.send(Phase::Retired).unwrap(); command(&control, Command::Stop);
                    (polls, slots, messages)
                }));
                match outcome { Ok(result) => result, Err(incident) => { let _=report.send(Phase::Failed); std::panic::resume_unwind(incident); } }
            }));
        }
        drop(report);
        phase(&events, Phase::Ready, cpus.len());
        let held = if occupancy == Occupancy::Claimed {
            inbox.push("sigterm");
            Some(inbox.claim_front(None).unwrap().unwrap())
        } else {
            None
        };
        if occupancy == Occupancy::Queued {
            for _ in 0..total {
                inbox.push("sigterm");
            }
        }
        if occupancy != Occupancy::Stream {
            published.store(true, Ordering::Release);
        }
        for command in &commands {
            command.send(Command::Run).unwrap();
        }
        if occupancy == Occupancy::Stream {
            pin(6);
            for _ in 0..total {
                inbox.push("sigterm");
                std::thread::yield_now();
            }
            published.store(true, Ordering::Release);
        }
        phase(&events, Phase::Done, cpus.len());
        if occupancy != Occupancy::Claimed {
            assert!(!inbox.has_pending());
        }
        drop(held);
        for command in &commands {
            command.send(Command::Finish).unwrap();
        }
        phase(&events, Phase::Retired, cpus.len());
        assert!(!inbox.has_pending());
        for command in commands {
            command.send(Command::Stop).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let messages: usize = results.iter().map(|r| r.2).sum();
    assert_eq!(
        messages,
        event_count * (subscribers * cpus.len() + usize::from(server))
    );
    println!(
        "library_test_cfg=false test_observability=false work={work:?} occupancy={occupancy:?} server={server} subscribers={subscribers} cpus={cpus:?} results={results:?} work_digest={total}:{messages}"
    );
}
