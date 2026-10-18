//! Real compiled Bif0 loops on actual same-VM scheduler homes.
//! The registered fixture bytes and pinned OTP 29.0.5 differential are
//! qualified.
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
    Prepared(usize),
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
fn graph(population: usize) -> Term {
    list(
        (1..=population)
            .map(|value| integer(value as i64))
            .collect(),
    )
}

fn activate_workload(
    scheduler: &mut crate::Scheduler,
    strip_hints: bool,
) -> Arc<dreamvm_code_server::ActivatedExecutionModule> {
    use dreamvm_ir::Instruction;
    use dreamvm_term::BifResolver;
    let parsed = dreamvm_loader::parse_beam(include_bytes!(
        "../../dreamvm-test-fixtures/fixtures/bif0_dispatch_perf.beam"
    ))
    .unwrap();
    let bifs = scheduler.env.bifs.bif_table.as_ref();
    let mut module = dreamvm_ir::lower(&parsed, bifs).unwrap();
    for (name, arity, expected) in [
        ("self_loop", 3, vec!["self"]),
        ("node_loop", 3, vec!["node"]),
        ("alternating_loop", 4, vec!["self", "node"]),
        ("control_loop", 2, vec![]),
    ] {
        let entry = module
            .resolve_function(
                &erly_symbols::Atom::from_utf8(name.as_bytes()).unwrap(),
                arity,
            )
            .unwrap();
        // lower.rs uses disasm Function::entry, the label immediately after
        // func_info; scanning to the next FuncInfo includes this whole body.
        // The actual generated instruction assertion below remains mandatory.
        let body = module.instructions[entry..]
            .iter()
            .take_while(|instruction| !matches!(instruction, Instruction::FuncInfo { .. }));
        let mut actual = Vec::new();
        for instruction in body {
            if let Instruction::Bif0 { dest, .. } = instruction {
                let owner = module.atom(dest.module).unwrap();
                let function = module.atom(dest.function).unwrap();
                assert_eq!(owner.as_str(), "erlang");
                assert_eq!(dest.arity, 0);
                assert_eq!(dest.bif_ref(), bifs.resolve_static_bif(owner, function, 0));
                assert_eq!(
                    dest.process_bif_index(),
                    bifs.resolve_process_bif_index(owner, function, 0)
                );
                assert!(dest.bif_ref().is_some() || dest.process_bif_index().is_some());
                actual.push(function.as_str().to_owned());
            }
        }
        assert_eq!(
            actual, expected,
            "actual compiled {name} hot-loop Bif0 sequence"
        );
    }
    if strip_hints {
        for instruction in &mut module.instructions {
            if let Instruction::Bif0 { dest, .. } = instruction {
                *dest = dreamvm_ir::ExtFunc::new(dest.module, dest.function, dest.arity);
            }
        }
    }
    scheduler
        .activate_portable_module(Arc::new(module))
        .unwrap()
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
        panic!("Bif0 home {home} failed")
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
    population: usize,
    expected_node: &erly_symbols::Atom,
    prep_deadline: Instant,
    commands: Receiver<Command>,
    report: &Sender<Event>,
) -> String {
    pin(cpu);
    scheduler.kernel.claim_resident_home().unwrap();
    assert_eq!(scheduler.id.0 as usize, home + 1);
    assert_eq!(
        scheduler.vm_identity_domain().wire_identity().atom(),
        expected_node
    );
    let function = scheduler.atom_table().intern("run").unwrap();
    let rounds = if case == "alternating" {
        count / 2
    } else {
        count
    };
    let expected = graph(population);
    let args = [
        Term::Atom(erly_symbols::Atom::from_utf8(case.as_bytes()).unwrap()),
        integer(rounds as i64),
        expected.clone(),
    ];
    let entry = scheduler
        .prepare_selected_direct_entry(function, &args)
        .unwrap();
    let pid = scheduler
        .try_spawn_activated_module(module, entry, SpawnOpts::default())
        .unwrap();
    assert!(scheduler.kernel.contains_resident(&pid));
    report.send(Event::Born(home, pid.clone())).unwrap();
    // Admission runs only to the real receive park; expected identities come
    // from the original runtime and are delivered after every home is ready.
    let mut steps = 0usize;
    let mut other = 0usize;
    let mut parks = 0usize;
    loop {
        assert!(
            Instant::now() < prep_deadline,
            "absolute preparation deadline"
        );
        let waiting = scheduler
            .kernel
            .with_resident(&pid, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process.inbox.message_len() == 0
                    && process.pending_trap.is_none()
            })
            .unwrap_or(false);
        if waiting {
            break;
        }
        steps += 1;
        match scheduler.run_one() {
            crate::RunResult::Drained => {
                parks += 1;
                scheduler.park_for_io_public(1);
            }
            crate::RunResult::Exception(..)
            | crate::RunResult::Exited(..)
            | crate::RunResult::HaltRequested(_)
            | crate::RunResult::NodeTerminated(_) => panic!("original task failed before Go"),
            _ => other += 1,
        }
    }
    report.send(Event::Prepared(home)).unwrap();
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
    let go = Term::Tuple(vec![
        Term::Atom(erly_symbols::Atom::known("bif0_go")),
        Term::Pid(pid.to_erly()),
        Term::Atom(expected_node.clone()),
    ]);
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &go,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(64, 1024),
    )
    .unwrap();
    let envelope = dreamvm_resources::OwnedMessageEnvelope::from_etf_recipe(
        recipe,
        dreamvm_resources::StagedToken::Reset,
        false,
        dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known("bif0_bench")),
    );
    assert!(
        scheduler
            .kernel
            .publish_selected_message_envelope(&pid, envelope, true)
            .unwrap()
            .is_some()
    );
    let mut completed = false;
    let mut finishing = false;
    let mut announced_done = false;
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
            "home {home} absolute Bif0 phase deadline"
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
                    Term::Atom(erly_symbols::Atom::known("bif0_done"))
                );
                assert_eq!(fields[1], Term::Pid(pid.to_erly()));
                assert_eq!(fields[2], Term::Atom(expected_node.clone()));
                assert_eq!(fields[3], integer(count as i64));
                assert_eq!(
                    fields[4], expected,
                    "original retained graph; every Bif0 result was checked by BEAM"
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
            | crate::RunResult::NodeTerminated(_) => panic!("Bif0 owner did not complete normally"),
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
    let case = std::env::var("DREAM_BIF0_CASE").unwrap();
    let total: usize = std::env::var("DREAM_BIF0_TOTAL").unwrap().parse().unwrap();
    let cpus = std::env::var("DREAM_BIF0_CPUS")
        .unwrap()
        .split(',')
        .map(|cpu| cpu.parse::<usize>().unwrap())
        .collect::<Vec<_>>();
    let owners = cpus.len();
    assert!(matches!(owners, 1 | 4));
    assert!(total > 0 && total <= 262144 && total.is_multiple_of(owners));
    assert!(matches!(
        case.as_str(),
        "self" | "node" | "alternating" | "no_bif0"
    ));
    if case == "alternating" {
        assert!(total.is_multiple_of(2 * owners));
    }
    let population: usize = std::env::var("DREAM_BIF0_POPULATION")
        .unwrap()
        .parse()
        .unwrap();
    let strip_hints: bool = std::env::var("DREAM_BIF0_STRIP_HINTS")
        .unwrap()
        .parse()
        .unwrap();
    assert!(matches!(population, 0 | 4096));
    assert!(population == 0 || owners == 1 && matches!(case.as_str(), "self" | "node"));
    assert!(
        !strip_hints || owners == 1 && population == 0 && matches!(case.as_str(), "self" | "node")
    );
    let allowed = rustix::thread::sched_getaffinity(None).unwrap();
    for (index, &cpu) in cpus.iter().enumerate() {
        assert!(cpu < rustix::thread::CpuSet::MAX_CPU && allowed.is_set(cpu));
        assert!(!cpus[..index].contains(&cpu));
    }
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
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
    let module = activate_workload(&mut primary, strip_hints);
    let expected_node = primary.vm_identity_domain().wire_identity().atom().clone();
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
            let expected_node = &expected_node;
            let (control, commands) = mpsc::channel();
            controls.push(control);
            workers.push(
                std::thread::Builder::new()
                    .name(format!("bif0-dispatch-{home}"))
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
                                    population,
                                    expected_node,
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
        let mut prepared = vec![false; owners];
        for _ in 0..2 * owners {
            match receive(&events, prep_deadline) {
                Event::Born(home, pid) => assert!(originals[home].replace(pid).is_none()),
                Event::Prepared(home) => {
                    assert!(originals[home].is_some() && !prepared[home]);
                    prepared[home] = true;
                }
                _ => panic!("original birth and actual receive park before Go"),
            }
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
    let target_calls = if case == "no_bif0" { 0 } else { total };
    let control_rounds = if case == "no_bif0" { total } else { 0 };
    println!(
        "ordinary_library=true test=false observers=false topology=same-vm-scheduler-homes owners={owners} case={case} count={total} target_calls={target_calls} control_rounds={control_rounds} population={population} strip_hints={strip_hints} normal_exits={owners} worker_stack_bytes={} prep_seconds=600 work_seconds=600 teardown_seconds=600",
        crate::BEAM_INTERP_STACK_SIZE
    );
    println!("work_digest={case}:{total}:{owners}:{population}:{strip_hints}");
}
