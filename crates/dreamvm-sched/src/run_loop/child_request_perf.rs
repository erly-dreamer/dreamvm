// Actual child lifecycle requests; constructed native children do not claim
// bytecode execution or hosted application throughput.
use super::*;
use dreamvm_node_substrate::SendDest;
use std::sync::atomic::{AtomicUsize, Ordering};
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
enum Case {
    Empty,
    Cutoff,
    Accepted,
    Rejected,
    Abandoned,
    Mixed,
}
#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Failed,
}

struct Child(Arc<AtomicUsize>);
impl Drop for Child {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::Relaxed);
    }
}
impl dreamvm_rust_process::RustProcess for Child {
    fn handle_message_owned(&mut self, _message: OwnedTerm) -> Vec<OwnedTerm> {
        Vec::new()
    }
}

fn pin(cpu: usize) {
    let mut affinity = rustix::thread::CpuSet::new();
    affinity.set(cpu);
    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
}
fn phase(receiver: &mpsc::Receiver<Phase>, expected: Phase, count: usize) {
    for _ in 0..count {
        assert_eq!(receiver.recv_timeout(DEADLINE).unwrap(), expected);
    }
}
fn step(scheduler: &mut Scheduler, work: Work) {
    std::hint::black_box(&mut *scheduler);
    match work {
        Work::Helper => scheduler.drain_spawn_child_requests(),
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

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let work = match read("DREAM_CHILD_WORK").as_str() {
        "helper" => Work::Helper,
        "slot" => Work::Slot,
        "compute" => Work::Compute,
        _ => panic!("unknown work"),
    };
    let case = match read("DREAM_CHILD_CASE").as_str() {
        "empty" => Case::Empty,
        "cutoff" => Case::Cutoff,
        "accepted" => Case::Accepted,
        "rejected" => Case::Rejected,
        "abandoned" => Case::Abandoned,
        "mixed" => Case::Mixed,
        _ => panic!("unknown case"),
    };
    let total: usize = read("DREAM_CHILD_TOTAL").parse().unwrap();
    let batch: usize = read("DREAM_CHILD_BATCH").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_CHILD_CPUS")
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(cpus.len()));
    assert!(batch <= 16);
    assert_eq!(batch == 0, matches!(case, Case::Empty | Case::Cutoff));
    assert!(work == Work::Helper || case == Case::Empty);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let primary = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .unwrap();
    let schedulers = crate::SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let count = total / cpus.len();
    let (report, events) = mpsc::channel();
    let results = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (send, control) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            workers.push(scope.spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    pin(cpu);
                    scheduler.kernel.claim_resident_home().unwrap();
                    if index == 0 && work == Work::Compute {
                        let repr = dreamvm_loader::parse_beam(include_bytes!("../../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam")).unwrap();
                        let module = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                        scheduler.activate_portable_module(Arc::new(module)).unwrap();
                    }
                    // An actual retained off-VM send owns the existing FIFO
                    // cutoff. No test-only override or disconnected sender.
                    if case == Case::Cutoff {
                        let pid = scheduler.kernel.spawn_resident(SpawnOpts::default());
                        let source = dreamvm_node_substrate::SelectedHostSendSource::from_etf(
                            &erly_etf::Term::SmallInteger(7), scheduler.vm_identity_domain(),
                        ).unwrap();
                        scheduler.kernel.accept_selected_off_vm_send(pid.clone(), SendDest::LocalPid(pid), source);
                        assert!(scheduler.kernel.selected_host_op_cutoff_active());
                    }
                    let baseline_residents = scheduler.kernel.resident_count();
                    let sender = scheduler.spawn_child_sender();
                    let called = Arc::new(AtomicUsize::new(0));
                    let dropped = Arc::new(AtomicUsize::new(0));
                    let (runtime_sender, runtime_receiver) = mpsc::channel();
                    let mut expected_calls = 0;
                    let mut expected_children = 0;
                    report.send(Phase::Ready).unwrap(); control.recv_timeout(DEADLINE).unwrap();
                    let before = scheduler.logical_slot_clock;
                    for _ in 0..if work == Work::Compute { 0 } else { count } {
                        let mut replies = Vec::with_capacity(batch);
                        for item in 0..batch {
                            let selected = if case == Case::Mixed {
                                match item % 3 { 0 => Case::Accepted, 1 => Case::Rejected, _ => Case::Abandoned }
                            } else { case };
                            let called = Arc::clone(&called);
                            let dropped = Arc::clone(&dropped);
                            let runtime_sender = runtime_sender.clone();
                            let ordinal = expected_calls;
                            if selected != Case::Abandoned { expected_calls += 1; }
                            if selected == Case::Accepted { expected_children += 1; }
                            let plan = crate::ChildPlan::new(SpawnOpts::default(), Box::new(move |admission, runtime| {
                                assert_ne!(selected, Case::Abandoned, "abandoned builder must never run");
                                assert_eq!(called.fetch_add(1, Ordering::Relaxed), ordinal, "factory FIFO");
                                if selected == Case::Rejected {
                                    return Err(Box::new(std::io::Error::other("child bench rejection")) as crate::ChildSpawnError);
                                }
                                runtime_sender.send(runtime).unwrap();
                                admission.seat_rust_process(Child(dropped), crate::ChildConfig::new("child-bench"))
                            }));
                            let (request, reply) = crate::SpawnChildRequest::new_blocking(plan);
                            sender.send(request).unwrap();
                            if selected == Case::Abandoned { drop(reply); } else { replies.push((selected, reply)); }
                        }
                        step(&mut scheduler, work);
                        let mut receipts = Vec::new();
                        for (selected, reply) in replies {
                            let result = reply.recv_timeout(DEADLINE).unwrap();
                            if selected == Case::Rejected {
                                assert_eq!(result.unwrap_err().downcast_ref::<std::io::Error>().unwrap().kind(), std::io::ErrorKind::Other);
                            } else {
                                let receipt = result.unwrap();
                                assert!(scheduler.kernel.contains_resident(receipt.pid()));
                                receipts.push(receipt);
                            }
                        }
                        // Retain each actual runtime receiver through receipt
                        // observation, then cancel the original startup owners.
                        let runtimes: Vec<_> = runtime_receiver.try_iter().collect();
                        assert_eq!(runtimes.len(), receipts.len());
                        drop(receipts); drop(runtimes);
                        if batch != 0 {
                            let deadline = Instant::now() + DEADLINE;
                            while scheduler.kernel.resident_count() != baseline_residents {
                                assert!(Instant::now() < deadline, "child cleanup deadline");
                                scheduler.drain_spawn_child_requests();
                            }
                        }
                    }
                    if work == Work::Compute {
                        let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
                        let activated = scheduler.env.modules.acquire_current_dispatch(&module).unwrap();
                        let entry = crate::EntryPoint { function: scheduler.atom_table().intern("run").unwrap(), args: vec![OwnedTerm::portable_small(count as i64).unwrap()] };
                        let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());
                        let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
                        assert!(matches!(result, erly_etf::Term::Integer(n) if i64::from(n)==count as i64) || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n)==count));
                    }
                    assert_eq!(called.load(Ordering::Relaxed), expected_calls);
                    assert_eq!(dropped.load(Ordering::Relaxed), expected_children);
                    let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                    report.send(Phase::Done).unwrap(); control.recv_timeout(DEADLINE).unwrap();
                    (expected_calls, expected_children, slots)
                }));
                match outcome { Ok(result) => result, Err(incident) => { let _=report.send(Phase::Failed); std::panic::resume_unwind(incident); } }
            }));
        }
        drop(report);
        phase(&events, Phase::Ready, cpus.len());
        for command in &commands {
            command.send(()).unwrap();
        }
        phase(&events, Phase::Done, cpus.len());
        for command in commands {
            command.send(()).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    let calls: usize = results.iter().map(|r| r.0).sum();
    let children: usize = results.iter().map(|r| r.1).sum();
    println!(
        "library_test_cfg=false test_observability=false work={work:?} case={case:?} batch={batch} cpus={cpus:?} results={results:?} work_digest={total}:{calls}:{children}"
    );
}
