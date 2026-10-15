// Owning retry polls, shared flight contention, and complete scheduler controls.
use super::*;
use crate::{EntryPoint, RunResult, SchedulerSet};
use dreamvm_code_server::{CodePermission, CodePermissionAdmission, CodePermissionPurpose};
use std::future::Future;
use std::hint::black_box;
use std::sync::mpsc;
use std::task::Waker;
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
enum Occupancy {
    Empty,
    Loading(usize),
    Activation,
    Publication,
}
#[derive(Clone, Copy, Debug)]
enum Work {
    Poll,
    Slot,
    Compute,
}
struct Setup {
    flights: Vec<(AtomIndex, FlightId, DreamPid)>,
    permission: Option<CodePermission>,
    loaded: Option<AtomIndex>,
}

fn permission(scheduler: &Scheduler) -> CodePermission {
    match scheduler
        .env
        .code_server
        .lock()
        .unwrap()
        .try_code_permission(CodePermissionPurpose::Mutation)
    {
        CodePermissionAdmission::Acquired(permission) => permission,
        _ => panic!("fixture owns the only code mutation permission"),
    }
}
fn begin(scheduler: &mut Scheduler, name: &str) -> (AtomIndex, FlightId, DreamPid) {
    let module = scheduler.env.atom_table.intern(name).unwrap();
    let waiter = scheduler.test_admit_resident(SpawnOpts::default());
    let flight = match scheduler
        .env
        .autoload
        .lock()
        .unwrap()
        .begin(&module, &waiter)
    {
        BeginFlight::Leader(flight) => flight,
        BeginFlight::Waiting => panic!("fixture module has one initial waiter"),
    };
    (module, flight, waiter)
}
impl Setup {
    fn new(scheduler: &mut Scheduler, occupancy: Occupancy) -> Self {
        let mut setup = Self {
            flights: Vec::new(),
            permission: None,
            loaded: None,
        };
        match occupancy {
            Occupancy::Empty => {}
            Occupancy::Loading(count) => {
                for index in 0..count {
                    setup
                        .flights
                        .push(begin(scheduler, &format!("retry_perf_loading_{index}")));
                }
            }
            Occupancy::Activation | Occupancy::Publication => {
                let fixture = if matches!(occupancy, Occupancy::Activation) {
                    "factorial"
                } else {
                    "on_load_ok"
                };
                let prepared = super::tests::prepared_fixture(scheduler, fixture);
                let row = begin(scheduler, prepared.info.name.as_str());
                if matches!(occupancy, Occupancy::Activation) {
                    setup.permission = Some(permission(scheduler));
                    scheduler.install_prepared_autoload(row.0.clone(), row.1, prepared);
                } else {
                    scheduler.install_prepared_autoload(row.0.clone(), row.1, prepared);
                    scheduler.advance_autoload_coordinator_admission();
                    assert!(
                        scheduler
                            .env
                            .autoload
                            .lock()
                            .unwrap()
                            .accepts_coordinator_terminal(&row.0, row.1)
                    );
                    setup.permission = Some(permission(scheduler));
                    for _ in 0..256 {
                        if !scheduler
                            .env
                            .autoload
                            .lock()
                            .unwrap()
                            .accepts_coordinator_terminal(&row.0, row.1)
                        {
                            break;
                        }
                        let result = scheduler.run_one();
                        assert!(
                            !matches!(result, RunResult::Exception(..)),
                            "hook must return ok: {result:?}"
                        );
                    }
                    let coordinator = scheduler.env.autoload.lock().unwrap();
                    assert!(coordinator.has_active_flights());
                    assert!(!coordinator.accepts_coordinator_terminal(&row.0, row.1));
                }
                assert!(!scheduler.env.modules.contains(&row.0));
                setup.loaded = Some(row.0.clone());
                setup.flights.push(row);
            }
        }
        setup
    }
    fn finish(self, scheduler: &mut Scheduler, notifiers: &[Arc<tokio::sync::Notify>]) -> usize {
        if let Some(permission) = self.permission {
            // Remove existing permits before arming every possible last poller's
            // Notify. The actual code-permission future must retain its waker
            // after the retry helper's local Arc has gone away.
            let mut context = Context::from_waker(Waker::noop());
            for notify in notifiers {
                while std::pin::pin!(notify.notified())
                    .as_mut()
                    .poll(&mut context)
                    .is_ready()
                {}
            }
            let mut waits: Vec<_> = notifiers
                .iter()
                .map(|notify| Box::pin(notify.notified()))
                .collect();
            for wait in &mut waits {
                wait.as_mut().enable();
            }
            permission.release().unwrap();
            assert!(
                waits
                    .iter_mut()
                    .any(|wait| wait.as_mut().poll(&mut context).is_ready()),
                "the stored retry waker nominates its actual scheduler"
            );
            drop(waits);
            scheduler.advance_autoload_activation_retries();
            assert!(
                scheduler
                    .env
                    .modules
                    .contains(self.loaded.as_ref().unwrap())
            );
        }
        let count = self.flights.len();
        for (module, flight, waiter) in self.flights {
            let loaded = self.loaded.as_ref() == Some(&module);
            if !loaded {
                scheduler.finish_autoload_flight(&module, flight, AutoloadCompletion::NoFile);
            }
            let (observed, completion) = scheduler
                .env
                .autoload
                .lock()
                .unwrap()
                .take_completion(&waiter)
                .unwrap();
            assert_eq!(observed, module);
            assert!(matches!(
                (loaded, completion),
                (true, AutoloadCompletion::Loaded) | (false, AutoloadCompletion::NoFile)
            ));
            scheduler.terminate_process(&waiter, dreamvm_process::ExitReason::Normal);
        }
        assert!(!scheduler.env.autoload.lock().unwrap().has_active_flights());
        count
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Command {
    Run,
    Finish,
    Stop,
}
#[derive(Debug, PartialEq, Eq)]
enum Phase {
    Ready,
    Done,
    Retired,
    Failed,
}
const PHASE_DEADLINE: Duration = Duration::from_secs(10);
fn expect_phase(events: &mpsc::Receiver<Phase>, expected: Phase, owners: usize) {
    for _ in 0..owners {
        assert_eq!(
            events
                .recv_timeout(PHASE_DEADLINE)
                .expect("worker phase deadline"),
            expected
        );
    }
}
fn receive(commands: &mpsc::Receiver<Command>, expected: Command) {
    assert_eq!(
        commands
            .recv_timeout(PHASE_DEADLINE)
            .expect("parent command deadline"),
        expected
    );
}

fn run(
    work: Work,
    occupancy: Occupancy,
    total: usize,
    cpus: &[usize],
    pin: bool,
) -> (u64, Vec<u64>) {
    assert!(total > 0 && !cpus.is_empty() && total.is_multiple_of(cpus.len()));
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_entries(dreamvm_persistent_term::BIF_REGISTRY.iter().copied());
    let primary = Scheduler::new(dreamvm_atom_table::AtomTable::default(), bifs).unwrap();
    // Construct only. Admission, interpretation, Store claiming and destruction
    // all occur on each final worker; a claimed scheduler never returns here.
    let schedulers = SchedulerSet::build(primary, cpus.len()).into_schedulers();
    let notifiers: Vec<_> = schedulers
        .iter()
        .map(|s| Arc::clone(&s.io.sched_inbox_notify))
        .collect();
    std::thread::scope(|scope| {
        let (report, events) = mpsc::channel();
        let mut commands = Vec::new();
        let mut handles = Vec::new();
        for (index, (mut scheduler, &cpu)) in schedulers.into_iter().zip(cpus).enumerate() {
            let (send, control) = mpsc::channel();
            commands.push(send);
            let report = report.clone();
            let notifiers = &notifiers;
            handles.push(scope.spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    if pin {
                        let mut affinity = rustix::thread::CpuSet::new();
                        affinity.set(cpu);
                        rustix::thread::sched_setaffinity(None, &affinity).unwrap();
                        assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), affinity);
                    }
                    scheduler.claim_test_resident_home();
                    // Verify an empty observation does not become retained readiness.
                    scheduler.advance_autoload_activation_retries();
                    // Activation must precede deliberately holding code permission.
                    if index == 0 && matches!(work, Work::Compute) {
                        let prepared = super::tests::prepared_fixture(&scheduler, "jit_tailchain");
                        scheduler.activate_portable_module(prepared.candidate).unwrap();
                    }
                    let setup = (index == 0).then(|| Setup::new(&mut scheduler, occupancy));
                    if index == 0 {
                        // Register the actual pending future even when a short
                        // compute command never reaches the 64-slot drain throttle.
                        scheduler.advance_autoload_activation_retries();
                    }
                    report.send(Phase::Ready).unwrap();
                    receive(&control, Command::Run);
                    let count = total / cpus.len();
                    let before = scheduler.logical_slot_clock;
                    match work {
                        Work::Poll => {
                            for _ in 0..count { scheduler.advance_autoload_activation_retries(); }
                        }
                        Work::Slot => {
                            for _ in 0..count {
                                let result = scheduler.run_one();
                                assert!(!matches!(result, RunResult::Exception(..)), "unexpected scheduler exception: {result:?}");
                                if matches!(occupancy, Occupancy::Empty | Occupancy::Loading(_)) {
                                    assert!(matches!(result, RunResult::Drained));
                                }
                                black_box(result);
                            }
                        }
                        Work::Compute => {
                            let module = scheduler.atom_table().intern("jit_tailchain").unwrap();
                            let activated = scheduler.env.modules.acquire_current_dispatch(&module).unwrap();
                            let entry = EntryPoint {
                                function: scheduler.atom_table().intern("run").unwrap(),
                                args: vec![OwnedTerm::portable_small(i64::try_from(count).unwrap()).unwrap()],
                            };
                            let pid = scheduler.spawn_activated_module(activated, entry, SpawnOpts::default());
                            let result = dreamvm_etf::owned_to_etf(scheduler.run_entry(&pid).unwrap()).unwrap();
                            assert!(matches!(result, erly_etf::Term::Integer(n) if i64::from(n) == i64::try_from(count).unwrap())
                                || matches!(result, erly_etf::Term::SmallInteger(n) if usize::from(n) == count));
                        }
                    }
                    let slots = scheduler.logical_slot_clock.wrapping_sub(before);
                    report.send(Phase::Done).unwrap();
                    let completed = if let Some(setup) = setup {
                        receive(&control, Command::Finish);
                        let completed = setup.finish(&mut scheduler, notifiers);
                        report.send(Phase::Retired).unwrap();
                        completed
                    } else { 0 };
                    receive(&control, Command::Stop);
                    // Scheduler drops on this worker after all shared polls stop.
                    (u64::try_from(count + completed).unwrap(), slots)
                }));
                match result {
                    Ok(digest) => digest,
                    Err(incident) => {
                        let _ = report.send(Phase::Failed);
                        std::panic::resume_unwind(incident);
                    }
                }
            }));
        }
        drop(report);
        expect_phase(&events, Phase::Ready, cpus.len());
        for command in &commands {
            command.send(Command::Run).unwrap();
        }
        expect_phase(&events, Phase::Done, cpus.len());
        commands[0].send(Command::Finish).unwrap();
        expect_phase(&events, Phase::Retired, 1);
        for command in &commands {
            command.send(Command::Stop).unwrap();
        }
        let results: Vec<_> = handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .collect();
        (
            results.iter().map(|(digest, _)| digest).sum(),
            results.into_iter().map(|(_, slots)| slots).collect(),
        )
    })
}

#[test]
fn real_retry_futures_outlive_poll_wakes_and_complete_exact_flights() {
    for occupancy in [
        Occupancy::Empty,
        Occupancy::Loading(1),
        Occupancy::Loading(64),
        Occupancy::Activation,
        Occupancy::Publication,
    ] {
        for work in [Work::Poll, Work::Slot, Work::Compute] {
            run(work, occupancy, 128, &[0], false);
        }
        for work in [Work::Poll, Work::Slot, Work::Compute] {
            run(work, occupancy, 128, &[0, 1, 2, 3], false);
        }
    }
}

#[test]
fn completed_intents_progress_when_the_last_flight_is_already_removed() {
    let mut scheduler = Scheduler::new(
        dreamvm_atom_table::AtomTable::default(),
        dreamvm_bif_erlang::BifTable::new(),
    )
    .unwrap();
    scheduler.claim_test_resident_home();
    let module = scheduler
        .atom_table()
        .intern("retry_perf_missing_intent")
        .unwrap();
    let pid = scheduler
        .test_admit_pending_beam(
            SpawnOpts::default(),
            dreamvm_process::SpawnIntent::Mfa {
                module: module.clone(),
                function: scheduler.atom_table().intern("run").unwrap(),
                args: vec![],
            },
        )
        .unwrap();
    let intent = scheduler.next_module_load_intent_id();
    let key = pid
        .local_parts(scheduler.kernel.state().identity_domain())
        .unwrap();
    assert!(
        scheduler
            .io
            .spawn_module_load_intents
            .insert(key, intent)
            .is_none()
    );
    assert!(
        scheduler
            .io
            .module_load_intents
            .insert(
                intent,
                PendingModuleLoadOperation::SpawnIntent {
                    pid: pid.clone(),
                    module: module.clone(),
                    completion: None,
                }
            )
            .is_none()
    );
    let flight = match scheduler.env.autoload.lock().unwrap().begin_intent(
        &module,
        intent,
        &scheduler.runtime_helper_pid,
    ) {
        BeginFlight::Leader(flight) => flight,
        _ => panic!("first intent starts its flight"),
    };
    scheduler.finish_autoload_flight(&module, flight, AutoloadCompletion::NoFile);
    assert!(!scheduler.env.autoload.lock().unwrap().has_active_flights());
    assert_eq!(scheduler.io.module_load_intents.len(), 1);
    scheduler.drain_autoload_preparations();
    assert!(matches!(
        scheduler.poll_spawn_intent_autoload(&pid, &module),
        SpawnIntentAutoload::Failed
    ));
    assert!(scheduler.io.module_load_intents.is_empty());
    assert!(scheduler.io.spawn_module_load_intents.is_empty());
    assert!(
        scheduler
            .env
            .autoload
            .lock()
            .unwrap()
            .take_intent_completion(intent)
            .is_none()
    );
}

#[test]
#[ignore = "fixed-work scheduler autoload retry release qualification"]
fn fixed_work() {
    let work = match std::env::var("DREAM_AUTOLOAD_WORK").unwrap().as_str() {
        "poll" => Work::Poll,
        "slot" => Work::Slot,
        "compute" => Work::Compute,
        _ => panic!("unknown work"),
    };
    let occupancy = match std::env::var("DREAM_AUTOLOAD_OCCUPANCY").unwrap().as_str() {
        "empty" => Occupancy::Empty,
        "loading1" => Occupancy::Loading(1),
        "loading64" => Occupancy::Loading(64),
        "activation" => Occupancy::Activation,
        "publication" => Occupancy::Publication,
        _ => panic!("unknown occupancy"),
    };
    let total: usize = std::env::var("DREAM_AUTOLOAD_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let cpus: Vec<usize> = std::env::var("DREAM_AUTOLOAD_CPUS")
        .unwrap()
        .split(',')
        .map(|s| s.parse().unwrap())
        .collect();
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let (digest, slots) = run(work, occupancy, total, &cpus, true);
    if matches!(work, Work::Compute) {
        let minimum: u64 = std::env::var("DREAM_AUTOLOAD_MIN_COMPUTE_SLOTS")
            .unwrap()
            .parse()
            .unwrap();
        assert!(minimum > 64 && slots.iter().all(|count| *count >= minimum));
    }
    println!("logical_slots_by_owner={slots:?}");
    println!("work_digest={total}:{digest}:{}", slots.iter().sum::<u64>());
}
