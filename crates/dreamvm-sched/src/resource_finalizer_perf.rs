// Actual resource admission and final release through shared scheduler domains.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc;

const DEADLINE: std::time::Duration = std::time::Duration::from_secs(30);

struct Probe(Arc<AtomicUsize>);

fn destructor(
    value: Box<dyn std::any::Any + Send>,
    _env: &mut dyn dreamvm_bif_traits::NifResourceCallbackEnv,
    _lease: dreamvm_resources::NativeResourceTypeLease,
) {
    value
        .downcast::<Probe>()
        .unwrap()
        .0
        .fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Work {
    Helper,
    Slot,
    Compute,
}

#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Failed,
}

fn expect(events: &mpsc::Receiver<Phase>, phase: Phase, count: usize) {
    for _ in 0..count {
        assert_eq!(events.recv_timeout(DEADLINE).unwrap(), phase);
    }
}

pub(crate) fn run_from_env() {
    let read = |key: &str| std::env::var(key).unwrap();
    let work = match read("DREAM_FINALIZER_WORK").as_str() {
        "helper" => Work::Helper,
        "slot" => Work::Slot,
        "compute" => Work::Compute,
        _ => panic!("unknown work"),
    };
    let batch: usize = read("DREAM_FINALIZER_BATCH").parse().unwrap();
    let retained: usize = read("DREAM_FINALIZER_RETAINED").parse().unwrap();
    let total: usize = read("DREAM_FINALIZER_TOTAL").parse().unwrap();
    let cpus: Vec<usize> = read("DREAM_FINALIZER_CPUS")
        .split(',')
        .map(|cpu| cpu.parse().unwrap())
        .collect();
    assert!(matches!(cpus.len(), 1 | 4));
    assert!(total > 0 && total <= 16_777_216 && total.is_multiple_of(cpus.len()));
    assert!(batch <= 64 && retained <= 4096);
    assert!(work != Work::Compute || batch == 0);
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
    let domain = primary.native_resource_domain();
    let mut transaction =
        dreamvm_resources::NativeResourceTransaction::new("finalizer_perf", "fixed-work");
    transaction
        .register(
            dreamvm_resources::NativeResourceRegistration::new::<Probe>()
                .with_name("fixed-work-finalizer")
                .with_destructor(Some(destructor)),
        )
        .unwrap();
    let types = Arc::new(
        transaction
            .finish()
            .bind_to_domain(Arc::clone(&domain), "finalizer_perf"),
    );
    types
        .open_resource_types(dreamvm_resources::NativeResourceOpenMode::Create)
        .unwrap();
    let lease = types.lease_for::<Probe>().unwrap();
    let callbacks = Arc::new(AtomicUsize::new(0));
    let schedulers = SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let count = total / cpus.len();
    let (report, events) = mpsc::channel();
    let slots = std::thread::scope(|scope| {
        let mut commands = Vec::new();
        let mut workers = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let (command, control) = mpsc::channel();
            commands.push(command);
            let report = report.clone();
            let lease = lease.clone();
            let callbacks = Arc::clone(&callbacks);
            workers.push(scope.spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let mut affinity = rustix::thread::CpuSet::new();
                    affinity.set(cpu);
                    rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    scheduler.kernel.claim_resident_home().unwrap();
                    if index == 0 && work == Work::Compute {
                        let repr = dreamvm_loader::parse_beam(include_bytes!(
                            "../../dreamvm-test-fixtures/fixtures/jit_tailchain.beam"
                        )).unwrap();
                        let candidate = dreamvm_ir::lower(&repr, scheduler.env.bifs.bif_table.as_ref()).unwrap();
                        scheduler.activate_portable_module(Arc::new(candidate)).unwrap();
                    }
                    let mut next_ref = 0_u32;
                    let mut allocate = || {
                        next_ref += 1;
                        dreamvm_resources::NativeResourceArc::new(
                            Probe(Arc::clone(&callbacks)), lease.clone(),
                            scheduler.vm_identity_domain().mint_ref([index as u32 + 1, 0, next_ref]).unwrap(),
                        ).unwrap()
                    };
                    let retained_resources: Vec<_> = (0..retained).map(|_| allocate()).collect();
                    report.send(Phase::Ready).unwrap();
                    control.recv_timeout(DEADLINE).unwrap();
                    let before = scheduler.logical_slot_clock;
                    match work {
                        Work::Helper | Work::Slot => {
                            for round in 0..count {
                                for item in 0..batch {
                                    // Real final release, unique reference, admission and enqueue.
                                    let reference = scheduler.vm_identity_domain().mint_ref([
                                        index as u32 + 1, 0,
                                        u32::try_from(retained + round * batch + item + 1).unwrap(),
                                    ]).unwrap();
                                    drop(dreamvm_resources::NativeResourceArc::new(
                                        Probe(Arc::clone(&callbacks)), lease.clone(), reference,
                                    ).unwrap());
                                }
                                if work == Work::Helper {
                                    std::hint::black_box(scheduler.drain_native_resource_finalizers());
                                } else {
                                    assert!(matches!(scheduler.run_one(), RunResult::Drained));
                                }
                            }
                        }
                        Work::Compute => {
                            let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
                            let activated = scheduler.env.modules.acquire_current_dispatch(&module).unwrap();
                            let entry = EntryPoint {
                                function: scheduler.atom_table().intern("run").unwrap(),
                                args: vec![OwnedTerm::portable_small(count as i64).unwrap()],
                            };
                            let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());
                            let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
                            assert!(matches!(result, erly_etf::Term::Integer(n) if i64::from(n) == count as i64)
                                || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n) == count));
                        }
                    }
                    let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                    report.send(Phase::Done).unwrap();
                    // All scheduler attachments stay alive until all production work finishes.
                    control.recv_timeout(DEADLINE).unwrap();
                    drop(retained_resources);
                    while scheduler.native_resource_domain.has_pending_finalizers() {
                        scheduler.drain_native_resource_finalizers();
                    }
                    slots
                }));
                match outcome {
                    Ok(slots) => slots,
                    Err(incident) => {
                        let _ = report.send(Phase::Failed);
                        std::panic::resume_unwind(incident);
                    }
                }
            }));
        }
        drop(report);
        expect(&events, Phase::Ready, cpus.len());
        for command in &commands {
            command.send(()).unwrap();
        }
        expect(&events, Phase::Done, cpus.len());
        assert_eq!(callbacks.load(Ordering::Relaxed), total * batch);
        assert!(!domain.has_pending_finalizers());
        for command in commands {
            command.send(()).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    assert_eq!(
        callbacks.load(Ordering::Relaxed),
        total * batch + retained * cpus.len()
    );
    assert!(!domain.has_pending_finalizers());
    if work == Work::Compute {
        assert!(slots.iter().all(|slots| *slots > 0));
    }
    println!(
        "library_test_cfg=false test_observability=false work={work:?} batch={batch} retained={retained} cpus={cpus:?} slots={slots:?} work_digest={total}:{}",
        callbacks.load(Ordering::Relaxed)
    );
}
