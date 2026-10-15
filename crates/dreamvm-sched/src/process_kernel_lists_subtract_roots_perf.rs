//! Real BEAM subtraction calls on actual same-VM scheduler homes.
use super::*;
use erly_etf::Term;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

const PREP: Duration = Duration::from_secs(600);
const WORK: Duration = Duration::from_secs(600);
const TEARDOWN: Duration = Duration::from_secs(600);

enum Command {
    Go(Instant, Arc<Vec<DreamPid>>),
    BeginTeardown(Instant),
    Release,
}
enum Event {
    Born(usize, DreamPid),
    WorkComplete(usize),
    Done(usize),
    Failed(usize),
}

fn integer(value: i64) -> Term {
    u8::try_from(value).map_or_else(
        |_| Term::Integer(i32::try_from(value).expect("authored count and list integers fit i32")),
        Term::SmallInteger,
    )
}

fn list(elements: Vec<Term>) -> Term {
    if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    }
}
fn expected(case: &str) -> Term {
    let range = |first, last| list((first..=last).map(integer).collect());
    let copies = |count, value: Term| list(vec![value; count]);
    match case {
        "rhs0" | "rhs1_miss" => range(1, 32),
        "rhs1_hit" => list((1..=32).filter(|value| *value != 16).map(integer).collect()),
        "duplicate32_full" | "duplicate4096_full" => Term::Nil,
        "duplicate32_partial" => copies(16, integer(3)),
        "unique32" => range(33, 64),
        "duplicate4096_disjoint" => copies(4096, integer(1)),
        "duplicate4096_partial" => copies(2048, integer(3)),
        "unique4096" => range(4097, 8192),
        "exact_numeric32" => copies(16, integer(1)),
        "compound32" => copies(
            32,
            Term::Tuple(vec![
                Term::Atom(erly_symbols::Atom::known("b")),
                list(vec![integer(7), integer(8), integer(9)]),
                Term::Binary(vec![10, 11, 12]),
            ]),
        ),
        _ => panic!("fixed authored subtraction case"),
    }
}

fn activate(
    scheduler: &mut crate::Scheduler,
    bytes: &[u8],
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    let parsed = dreamvm_loader::parse_beam(bytes).unwrap();
    let module = dreamvm_ir::lower(&parsed, scheduler.env.bifs.bif_table.as_ref()).unwrap();
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap()
}
fn pin(cpu: usize) {
    let mut mask = rustix::thread::CpuSet::new();
    mask.set(cpu);
    rustix::thread::sched_setaffinity(None, &mask).unwrap();
    assert_eq!(rustix::thread::sched_getaffinity(None).unwrap(), mask);
}
fn receive(events: &Receiver<Event>, deadline: Instant) -> Event {
    let event = events
        .recv_timeout(deadline.saturating_duration_since(Instant::now()))
        .expect("shared absolute phase deadline");
    if let Event::Failed(home) = event {
        panic!("subtraction home {home} failed")
    }
    event
}
fn physically_absent(scheduler: &crate::Scheduler, originals: &[DreamPid]) -> bool {
    let mut retained = false;
    scheduler
        .kernel
        .residents
        .visit_residents(|process| retained |= originals.contains(&process.pid));
    !retained
}

#[allow(
    clippy::too_many_arguments,
    reason = "keep real scheduler, authored workload and controller custody explicit"
)]
fn worker(
    mut scheduler: crate::Scheduler,
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    home: usize,
    cpu: usize,
    case: &str,
    count: usize,
    prep_deadline: Instant,
    commands: Receiver<Command>,
    report: &Sender<Event>,
) -> String {
    pin(cpu);
    scheduler.kernel.claim_resident_home().unwrap();
    assert_eq!(scheduler.id.0 as usize, home + 1);
    let function = scheduler.atom_table().intern("run").unwrap();
    let args = [
        Term::Atom(erly_symbols::Atom::from_utf8(case.as_bytes()).unwrap()),
        integer(count as i64),
    ];
    let entry = scheduler
        .prepare_selected_direct_entry(function, &args)
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_module(module, entry, SpawnOpts::default())
        .unwrap();
    assert!(scheduler.kernel.contains_resident(&pid));
    report.send(Event::Born(home, pid.clone())).unwrap();
    // No BEAM work starts until every actual home is admitted. A failed owner
    // disconnects the channel, rather than stranding a barrier participant.
    let Command::Go(mut deadline, originals) = commands
        .recv_timeout(prep_deadline.saturating_duration_since(Instant::now()))
        .expect("all real homes admitted")
    else {
        panic!("Go first")
    };
    assert!(originals.contains(&pid));
    assert!(originals.iter().all(|original| {
        original
            .local_parts(scheduler.vm_identity_domain())
            .is_some()
    }));
    let expected = expected(case);
    let mut completed = false;
    let mut finishing = false;
    let mut announced_done = false;
    let mut steps = 0usize;
    let mut other = 0usize;
    let mut parks = 0usize;
    loop {
        match commands.try_recv() {
            Ok(Command::Release) => {
                assert!(announced_done);
                let live = scheduler.kernel.state().live_set_handle();
                assert!(originals.iter().all(|original| !live.contains(original)
                    && !scheduler.kernel.contains_resident(original)));
                assert!(physically_absent(&scheduler, &originals));
                assert_eq!(scheduler.kernel.pending_owner_exit_retry_len(), 0);
                assert_eq!(scheduler.kernel.pending_resident_service_len(), 0);
                assert_eq!(scheduler.kernel.pending_resident_action_len(), 0);
                return format!(
                    "home={} calls={count} service_steps={steps} other_run_results={other} drained_parks={parks} results_verified=true all_originals_retired=true",
                    scheduler.id.0
                );
            }
            Ok(Command::BeginTeardown(teardown_deadline)) => {
                assert!(completed && !finishing);
                finishing = true;
                deadline = teardown_deadline;
            }
            Ok(Command::Go(..)) => panic!("one shared Go per owner"),
            Err(TryRecvError::Disconnected) => panic!("controller stopped"),
            Err(TryRecvError::Empty) => {}
        }
        assert!(
            Instant::now() < deadline,
            "home {home} absolute subtraction phase deadline"
        );
        steps += 1;
        match scheduler.run_one() {
            crate::RunResult::Exited(actual, crate::SchedulerExitReason::Normal, value) => {
                assert_eq!(actual, pid);
                assert!(!completed, "one original normal completion");
                let result = dreamvm_etf::owned_to_etf(value).unwrap();
                let Term::Tuple(fields) = &result else {
                    panic!("complete authored result tuple: {result:?}")
                };
                assert_eq!(fields.len(), 5);
                assert_eq!(
                    fields[0],
                    Term::Atom(erly_symbols::Atom::known("subtract_done"))
                );
                assert_eq!(fields[1], Term::Pid(pid.to_erly()));
                assert_eq!(fields[2], integer(count as i64));
                assert_eq!(
                    fields[3],
                    Term::Atom(erly_symbols::Atom::from_utf8(case.as_bytes()).unwrap())
                );
                assert_eq!(
                    fields[4], expected,
                    "complete final list; every repeated list was checked by BEAM"
                );
                std::hint::black_box(result);
                completed = true;
                report.send(Event::WorkComplete(home)).unwrap();
            }
            crate::RunResult::Drained => {
                parks += 1;
                scheduler.park_for_io_public(1);
            }
            crate::RunResult::Exception(..)
            | crate::RunResult::Exited(..)
            | crate::RunResult::HaltRequested(_)
            | crate::RunResult::NodeTerminated(_) => {
                panic!("subtraction owner did not complete normally")
            }
            _ => other += 1,
        }
        if finishing
            && completed
            && !announced_done
            && !scheduler.kernel.contains_resident(&pid)
            && physically_absent(&scheduler, std::slice::from_ref(&pid))
            && !scheduler.kernel.state().live_set_handle().contains(&pid)
            && !scheduler.kernel.has_beam_tasks()
            && scheduler.kernel.pending_owner_exit_retry_len() == 0
            && scheduler.kernel.pending_resident_service_len() == 0
            && scheduler.kernel.pending_resident_action_len() == 0
        {
            announced_done = true;
            report.send(Event::Done(home)).unwrap();
            // Every actual home continues service until global cleanup proof.
        }
    }
}

pub(crate) fn run_from_env() {
    let prep_deadline = Instant::now() + PREP;
    let case = std::env::var("DREAM_LISTS_SUBTRACT_CASE").unwrap();
    let total: usize = std::env::var("DREAM_LISTS_SUBTRACT_TOTAL")
        .unwrap()
        .parse()
        .unwrap();
    let cpus = std::env::var("DREAM_LISTS_SUBTRACT_CPUS")
        .unwrap()
        .split(',')
        .map(|cpu| cpu.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    let owners = cpus.len();
    assert!(matches!(owners, 1 | 4));
    assert!(total > 0 && total <= 32768 && total.is_multiple_of(owners));
    assert!(owners == 1 || matches!(case.as_str(), "unique32" | "duplicate4096_partial"));
    let _ = expected(&case);
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = dreamvm_bif_erlang::BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = crate::Scheduler::new(AtomTable::default(), bifs).unwrap();
    for bytes in [
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erlang.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/erts_internal.beam").as_slice(),
        include_bytes!("../../dreamvm-test-fixtures/fixtures/otp/lists.beam").as_slice(),
    ] {
        activate(&mut primary, bytes);
    }
    let module = activate(
        &mut primary,
        include_bytes!("../../dreamvm-test-fixtures/fixtures/lists_subtract_roots_perf.beam"),
    );
    let domain = primary.vm_identity_domain().clone();
    let environment = Arc::clone(&primary.env);
    let directory = primary.kernel.state().pid_directory_handle();
    let live = primary.kernel.state().live_set_handle();
    let schedulers = crate::SchedulerSet::build(primary, owners).into_schedulers();
    // Read back the real shared authorities before publishing any worker.
    for scheduler in &schedulers {
        assert!(scheduler.vm_identity_domain().same_vm(&domain));
        assert!(Arc::ptr_eq(&scheduler.env, &environment));
        assert!(Arc::ptr_eq(
            &scheduler.kernel.state().pid_directory_handle(),
            &directory
        ));
        assert!(Arc::ptr_eq(
            &scheduler.kernel.state().live_set_handle(),
            &live
        ));
    }
    let (report, events) = mpsc::channel();
    let receipts = std::thread::scope(|scope| {
        let mut controls = Vec::new();
        let mut workers = Vec::new();
        for (home, (scheduler, &cpu)) in schedulers.into_iter().zip(&cpus).enumerate() {
            let module = Arc::clone(&module);
            let report = report.clone();
            let case = &case;
            let (control, commands) = mpsc::channel();
            controls.push(control);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("lists-subtract-{home}"))
                    .stack_size(crate::BEAM_INTERP_STACK_SIZE)
                    .spawn_scoped(scope, move || {
                        let outcome =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                worker(
                                    scheduler,
                                    module,
                                    home,
                                    cpu,
                                    case,
                                    total / owners,
                                    prep_deadline,
                                    commands,
                                    &report,
                                )
                            }));
                        match outcome {
                            Ok(receipt) => receipt,
                            Err(panic) => {
                                let _ = report.send(Event::Failed(home));
                                std::panic::resume_unwind(panic)
                            }
                        }
                    })
                    .unwrap(),
            );
        }
        let mut originals = vec![None; owners];
        for _ in 0..owners {
            let Event::Born(home, pid) = receive(&events, prep_deadline) else {
                panic!("real task admission first")
            };
            assert!(originals[home].replace(pid).is_none());
        }
        let originals = Arc::new(
            originals
                .into_iter()
                .map(Option::unwrap)
                .collect::<Vec<_>>(),
        );
        for (index, pid) in originals.iter().enumerate() {
            assert!(!originals[..index].contains(pid));
        }
        let work_deadline = Instant::now() + WORK;
        for control in &controls {
            control
                .send(Command::Go(work_deadline, Arc::clone(&originals)))
                .unwrap();
        }
        let mut complete = vec![false; owners];
        for _ in 0..owners {
            let Event::WorkComplete(home) = receive(&events, work_deadline) else {
                panic!("all full result graphs within work phase")
            };
            assert!(!complete[home]);
            complete[home] = true;
        }
        let teardown_deadline = Instant::now() + TEARDOWN;
        for control in &controls {
            control
                .send(Command::BeginTeardown(teardown_deadline))
                .unwrap();
        }
        let mut done = vec![false; owners];
        for _ in 0..owners {
            let Event::Done(home) = receive(&events, teardown_deadline) else {
                panic!("physical normal cleanup")
            };
            assert!(!done[home]);
            done[home] = true;
        }
        for control in &controls {
            control.send(Command::Release).unwrap();
        }
        workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .collect::<Vec<_>>()
    });
    for receipt in receipts {
        println!("{receipt}");
    }
    println!(
        "ordinary_library=true test=false observers=false topology=same-vm-scheduler-homes owners={owners} case={case} calls={total} normal_exits={owners} worker_stack_bytes={} prep_seconds=600 work_seconds=600 teardown_seconds=600",
        crate::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={case}:{total}:{owners}");
}
